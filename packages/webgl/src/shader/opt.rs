// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode optimizer, register allocator, trivial-shader classifier, and bounds verifier.
//! Pipeline: copy propagation and dead-op elimination, basic-block CSE with `MulAdd`/`SinCos`
//! fusion, draw-invariant hoisting plus reciprocal division, masked-store sinking, vector-run
//! coalescing, linear-scan register allocation, then bounds/mask-depth verification.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::math::Lane4;
use crate::shader::ir::{
    needs_quad_neighbours, BitOp, CmpOp, CompiledShader, Op, RawShader, ShaderStage,
    TrivialFragment, VecBinOp, VecUnOp, MASK_STACK_DEPTH,
};

mod reduction;

/// Deterministic hasher for compiler-internal IR keys. Shaders are bounded by the bytecode op
/// budget, so opt.rs never hashes untrusted input, and dropping `RandomState` removes SipHash and
/// per-map seed initialization from Wasm.
#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = self.hash.rotate_left(5) ^ word;
        self.hash = self.hash.wrapping_mul(0x517cc1b727220a95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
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

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
type FxHashSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// Sparse register-keyed map backed by a dense vector; verified register ids stay below the
/// register count, so a lookup is one indexed read with no hashing or per-entry allocation.
#[derive(Default)]
struct RegMap<V> {
    slots: Vec<Option<V>>,
}

impl<V: Copy> RegMap<V> {
    fn new(len: usize) -> Self {
        Self {
            slots: vec![None; len],
        }
    }

    #[inline]
    fn get(&self, r: u16) -> Option<V> {
        self.slots.get(r as usize).copied().flatten()
    }

    #[inline]
    fn insert(&mut self, r: u16, value: V) {
        let i = r as usize;
        if i >= self.slots.len() {
            self.slots.resize(i + 1, None);
        }
        self.slots[i] = Some(value);
    }

    #[inline]
    fn remove(&mut self, r: u16) {
        if let Some(slot) = self.slots.get_mut(r as usize) {
            *slot = None;
        }
    }

    /// Overwrites an existing slot without growing the map, for verified register ids.
    #[inline]
    fn set_in_range(&mut self, r: u16, value: V) {
        if let Some(slot) = self.slots.get_mut(r as usize) {
            *slot = Some(value);
        }
    }

    fn contains(&self, r: u16) -> bool {
        self.slots.get(r as usize).is_some_and(Option::is_some)
    }

    fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    fn clear(&mut self) {
        self.slots.fill(None);
    }

    /// Empties the map and sizes it for `len` registers, keeping the allocation.
    fn reset(&mut self, len: usize) {
        if self.slots.len() == len {
            self.clear();
        } else {
            self.slots.clear();
            self.slots.resize(len, None);
        }
    }

    fn copy_from(&mut self, other: &Self) {
        self.slots.clear();
        self.slots.extend_from_slice(&other.slots);
    }

    fn retain(&mut self, mut f: impl FnMut(u16, V) -> bool) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if let Some(v) = *slot {
                if !f(i as u16, v) {
                    *slot = None;
                }
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = (u16, V)> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| (*slot).map(|v| (i as u16, v)))
    }
}

/// Monotonic identity for optimized shaders. The VM keys its fast-op cache on it, so a freed
/// `ops` allocation reused at the same address can never alias another program.
static NEXT_SHADER_ID: AtomicU64 = AtomicU64::new(0);

/// Most ops a same-block fusion scan may walk, so a straight-line shader stays linear.
const MAX_LOCAL_SCAN: usize = 128;

/// Most loops `hoist_loop_invariants` examines. Each structured loop rescans the whole stream, so
/// a many-loop shader keeps its loop bodies intact rather than paying a rescan per loop.
const MAX_HOIST_LOOPS: usize = 64;

/// Most sweeps `fold_constant_branches` runs. Each sweep folds every branch it finds, so a
/// straight-line shader converges in one; a chain of folds that only exposes the next one costs
/// one sweep per link, and this bounds that chain without ever rescanning per branch.
const MAX_BRANCH_FOLD_SWEEPS: usize = 64;

/// Most registers one `if` conversion may taint. The closure is linear in the ops it touches, and
/// a wider taint only loses an optimization, so a chain of masked writes stops converting.
const MAX_IF_TAINT: usize = 256;

/// Allocates the next nonzero shader id.
fn next_shader_id() -> u64 {
    NEXT_SHADER_ID.fetch_add(1, Ordering::Relaxed) + 1
}

/// True when `r` lies in the non-wrapping query range `base..base + len`.
#[inline(always)]
fn in_query(r: u16, base: u16, len: u32) -> bool {
    let r = u32::from(r);
    r >= u32::from(base) && r < u32::from(base) + len
}

/// True when `r` lies in the wrapping lane span `base..base + count`.
#[inline(always)]
fn lane_has(r: u16, base: u16, count: u32) -> bool {
    count >= 65536 || u32::from(r.wrapping_sub(base)) < count
}

/// True when the wrapping lane span `base..base + count` intersects `qbase..qbase + qlen`.
#[inline]
fn span_hits_query(base: u16, count: u32, qbase: u16, qlen: u32) -> bool {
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
fn span_max_end(base: u16, count: u32) -> usize {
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
fn mark_reg(flags: &mut [bool], r: u16, value: bool) {
    if let Some(slot) = flags.get_mut(r as usize) {
        *slot = value;
    }
}

/// Marks every lane of the wrapping span `base..base + count`, filling contiguous runs at once.
#[inline]
fn mark_span(flags: &mut [bool], base: u16, count: u32, value: bool) {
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
fn bump_reg(counts: &mut [u32], r: u16) {
    if let Some(slot) = counts.get_mut(r as usize) {
        *slot += 1;
    }
}

/// Adds one per lane of the wrapping span `base..base + count` in `counts`.
#[inline]
fn bump_span(counts: &mut [u32], base: u16, count: u32) {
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
fn push_span(out: &mut Vec<u16>, base: u16, count: u32) {
    for k in 0..count {
        out.push(base.wrapping_add(k as u16));
    }
}

/// Marks `r` live and queues it the first time it becomes live.
#[inline]
fn mark_live_reg(live: &mut [bool], queue: &mut Vec<u16>, r: u16) {
    if let Some(slot) = live.get_mut(r as usize) {
        if !*slot {
            *slot = true;
            queue.push(r);
        }
    }
}

/// Records one adjacency site for `r`.
#[inline(always)]
fn fill_site(cursor: &mut [u32], idx: &mut [u32], r: u16, site: u32) {
    if let Some(slot) = cursor.get_mut(r as usize) {
        if let Some(dst) = idx.get_mut(*slot as usize) {
            *dst = site;
            *slot += 1;
        }
    }
}

/// Marks `r` tainted, queuing it and counting the new taint.
#[inline]
fn taint_reg(tainted: &mut [bool], queue: &mut Vec<u16>, count: &mut usize, r: u16) {
    if let Some(slot) = tainted.get_mut(r as usize) {
        if !*slot {
            *slot = true;
            *count += 1;
            queue.push(r);
        }
    }
}

/// Read operands of an op as single registers (`$one!`) and contiguous ranges (`$range!`).
macro_rules! op_reads {
    ($op:expr, $one:ident, $range:ident) => {
        match *$op {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. } => $one!(src),
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. } => {
                $one!(a);
                $one!(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::ExitIfCmp { a, b, flag: c, .. } => {
                $one!(a);
                $one!(b);
                $one!(c);
            }
            Op::ExitIf { cond, flag, .. } => {
                $one!(cond);
                $one!(flag);
            }
            Op::EndIfExit { flag, .. } => $one!(flag),
            Op::Select { cond, t, f: fv, .. } => {
                $one!(cond);
                $one!(t);
                $one!(fv);
            }
            Op::Dot3 { a, b, .. } | Op::Cross3 { a, b, .. } => {
                $range!(a, 3u32);
                $range!(b, 3u32);
            }
            Op::Reflect3 { i, n, .. } => {
                $range!(i, 3u32);
                $range!(n, 3u32);
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = u32::from(count);
                if flags & 0b100 != 0 {
                    for _ in 0..count {
                        $one!(x);
                    }
                } else {
                    $range!(x, n);
                }
                if flags & 0b1 != 0 {
                    for _ in 0..count {
                        $one!(e0);
                    }
                } else {
                    $range!(e0, n);
                }
                if flags & 0b10 != 0 {
                    for _ in 0..count {
                        $one!(e1);
                    }
                } else {
                    $range!(e1, n);
                }
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                count,
                ..
            } => {
                if score != u16::MAX {
                    $one!(score);
                    $range!(dst, 3u32);
                }
                $range!(dir, 3u32);
                $range!(base, u32::from(count).saturating_mul(3));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                $range!(dir, 3u32);
                $range!(base, u32::from(count).saturating_mul(3));
            }
            Op::Step { edge, x, .. } => {
                $one!(edge);
                $one!(x);
            }
            Op::MaskedClearIf { dst, cond } => {
                $one!(dst);
                $one!(cond);
            }
            Op::Norm3 { src, .. } => $range!(src, 3u32),
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => $range!(src, u32::from(count)),
            Op::VecFmaddS { count, a, s, c, .. }
            | Op::VecMaskedFmaddS { count, a, s, c, .. }
            | Op::VecFmsubS { count, a, s, c, .. } => {
                $one!(s);
                $range!(a, u32::from(count));
                $range!(c, u32::from(count));
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
                $range!(c, u32::from(count));
            }
            Op::VecSelect {
                count,
                cond,
                t,
                f: fv,
                ..
            } => {
                $one!(cond);
                $range!(t, u32::from(count));
                $range!(fv, u32::from(count));
            }
            Op::VecBinS { count, a, s, .. } => {
                $one!(s);
                $range!(a, u32::from(count));
            }
            Op::VecBin { count, a, b, .. } => {
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
            }
            Op::VecStoreOutput { src, count, .. } => $range!(src, u32::from(count)),
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => $one!(cond),
            Op::LoadUniformIndexed { idx, .. } => $one!(idx),
            Op::StoreRegIndexed {
                idx,
                src,
                base,
                stride,
                len,
            } => {
                $one!(idx);
                $one!(src);
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::LoadRegIndexed {
                idx,
                base,
                stride,
                len,
                ..
            } => {
                $one!(idx);
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::Sample2D { u, v, .. } => {
                $one!(u);
                $one!(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                $one!(u);
                $one!(v);
                $one!(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                $one!(x);
                $one!(y);
                $one!(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                $one!(x);
                $one!(y);
                $one!(lod);
            }
            Op::TextureSize2D { lod, .. } => $one!(lod),
            Op::ReturnVec4 { src } => $range!(src, 4u32),
            Op::SampleCubeLod { dir, lod, .. } => {
                $range!(dir, 3u32);
                $one!(lod);
            }
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                $one!(u);
                $one!(v);
                $one!(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                $one!(u);
                $one!(v);
                $one!(layer);
            }
            Op::Sample2DArrayLod { uvl, lod, .. } => {
                $range!(uvl, 3u32);
                $one!(lod);
            }
            Op::Sample3D { u, v, w, .. } => {
                $one!(u);
                $one!(v);
                $one!(w);
            }
            Op::Sample3DLod { uvw, lod, .. } => {
                $range!(uvw, 3u32);
                $one!(lod);
            }
            Op::TexelFetch2DArray { xyl, lod, .. } => {
                $range!(xyl, 3u32);
                $one!(lod);
            }
            Op::TexelFetch3D { xyz, lod, .. } => {
                $range!(xyz, 3u32);
                $one!(lod);
            }
            Op::TextureSize3D { lod, .. } => $one!(lod),
            Op::BitUn { src, .. } => $one!(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                $one!(val);
                $one!(offset);
                $one!(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                $one!(base);
                $one!(insert);
                $one!(offset);
                $one!(bits);
            }
            Op::VecMixS { count, a, b, t, .. } => {
                $one!(t);
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
            }
            Op::VecClampS {
                count, src, lo, hi, ..
            } => {
                $one!(lo);
                $one!(hi);
                $range!(src, u32::from(count));
            }
            Op::UniformSpan { .. }
            | Op::LoadBuiltin { .. }
            | Op::LoadInput { .. }
            | Op::VecLoadInput { .. }
            | Op::LoadConst { .. }
            | Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    };
}

/// Written operands of an op as single registers (`$one!`) and contiguous ranges (`$range!`).
macro_rules! op_writes {
    ($op:expr, $one:ident, $range:ident) => {
        match *$op {
            Op::LoadBuiltin { dst, .. }
            | Op::LoadInput { dst, .. }
            | Op::LoadUniformIndexed { dst, .. }
            | Op::LoadRegIndexed { dst, .. }
            | Op::LoadConst { dst, .. }
            | Op::Mov { dst, .. }
            | Op::MaskedMov { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Mod { dst, .. }
            | Op::FloorMod { dst, .. }
            | Op::Neg { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::BitCast { dst, .. }
            | Op::Dot3 { dst, .. }
            | Op::Lt { dst, .. }
            | Op::Le { dst, .. }
            | Op::Gt { dst, .. }
            | Op::Ge { dst, .. }
            | Op::Eq { dst, .. }
            | Op::Ne { dst, .. }
            | Op::Step { dst, .. }
            | Op::And { dst, .. }
            | Op::Or { dst, .. }
            | Op::Not { dst, .. }
            | Op::Select { dst, .. }
            | Op::Sin { dst, .. }
            | Op::Cos { dst, .. }
            | Op::Tan { dst, .. }
            | Op::Asin { dst, .. }
            | Op::Acos { dst, .. }
            | Op::Atan { dst, .. }
            | Op::Sinh { dst, .. }
            | Op::Cosh { dst, .. }
            | Op::Tanh { dst, .. }
            | Op::Sqrt { dst, .. }
            | Op::Rsqrt { dst, .. }
            | Op::Abs { dst, .. }
            | Op::Floor { dst, .. }
            | Op::Fract { dst, .. }
            | Op::Exp { dst, .. }
            | Op::Exp2 { dst, .. }
            | Op::Log { dst, .. }
            | Op::Log2 { dst, .. }
            | Op::Sign { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Round { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::DfDx { dst, .. }
            | Op::DfDy { dst, .. }
            | Op::Fwidth { dst, .. }
            | Op::MaskedAdd { dst, .. }
            | Op::MaskedSub { dst, .. }
            | Op::MaskedMul { dst, .. }
            | Op::MaskedMulAdd { dst, .. }
            | Op::MaskedClearIf { dst, .. }
            | Op::ReduceDot3 { dst, .. }
            | Op::BitUn { dst, .. }
            | Op::BitfieldExtract { dst, .. }
            | Op::BitfieldInsert { dst, .. }
            | Op::ExitIf { flag: dst, .. }
            | Op::ExitIfCmp { flag: dst, .. }
            | Op::EndIfExit { flag: dst, .. } => $one!(dst),
            Op::SinCos {
                dst_sin, dst_cos, ..
            } => {
                $one!(dst_sin);
                $one!(dst_cos);
            }
            Op::Cross3 { dst, .. }
            | Op::Norm3 { dst, .. }
            | Op::Reflect3 { dst, .. }
            | Op::ArgDot3 { dst, .. } => $range!(dst, 3u32),
            Op::Smoothstep { dst, count, .. } => $range!(dst, u32::from(count)),
            Op::VecMov { count, dst, .. }
            | Op::VecLoadInput { count, dst, .. }
            | Op::VecMaskedMov { count, dst, .. }
            | Op::VecBin { count, dst, .. }
            | Op::VecBinS { count, dst, .. }
            | Op::VecUn { count, dst, .. }
            | Op::VecFmaddS { count, dst, .. }
            | Op::VecMaskedFmaddS { count, dst, .. }
            | Op::VecFmadd { count, dst, .. }
            | Op::VecFmsubS { count, dst, .. }
            | Op::VecSelect { count, dst, .. }
            | Op::VecMixS { count, dst, .. }
            | Op::VecClampS { count, dst, .. } => $range!(dst, u32::from(count)),
            Op::Sample2D { dst, .. }
            | Op::Sample2DLod { dst, .. }
            | Op::SampleCube { dst, .. }
            | Op::TexelFetch2D { dst, .. }
            | Op::SampleCubeLod { dst, .. }
            | Op::Sample2DArray { dst, .. }
            | Op::Sample2DArrayLod { dst, .. }
            | Op::Sample3D { dst, .. }
            | Op::Sample3DLod { dst, .. }
            | Op::TexelFetch2DArray { dst, .. }
            | Op::TexelFetch3D { dst, .. } => $range!(dst, 4u32),
            Op::Sample2DShadow { dst, .. } => $one!(dst),
            Op::TextureSize2D { dst, .. } => $range!(dst, 2u32),
            Op::TextureSize3D { dst, .. } => $range!(dst, 3u32),
            Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::StoreOutput { .. }
            | Op::VecStoreOutput { .. }
            | Op::Jump { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard
            | Op::UniformSpan { .. }
            | Op::ReturnVec4 { .. } => {}
        }
    };
}

/// Where `for_each_scalar_read_mut` sends each scalar operand it visits.
enum ScalarReadMap<'a> {
    Regs(&'a RegMap<u16>),
    Custom(&'a mut dyn FnMut(&mut u16)),
}

/// Applies a `ScalarReadMap` and records whether a register was rewritten.
struct ScalarReadState<'a> {
    map: ScalarReadMap<'a>,
    changed: bool,
}

impl<'a> ScalarReadState<'a> {
    fn new(map: ScalarReadMap<'a>) -> Self {
        Self {
            map,
            changed: false,
        }
    }

    #[inline(always)]
    fn map(&mut self, r: &mut u16) {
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

impl Op {
    /// Jump target of a control-flow op, if it has one.
    fn jump_target(&self) -> Option<u32> {
        match *self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => Some(target),
            _ => None,
        }
    }

    fn remap_target(&mut self, remap: &[u32]) {
        match self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => {
                if let Some(mapped) = remap.get(*target as usize) {
                    *target = *mapped;
                }
            }
            _ => {}
        }
    }

    /// Ends a straight-line block: control flow, a mask pop, or a lane retirement.
    fn is_control(&self) -> bool {
        matches!(
            self,
            Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
                | Op::ReturnVec4 { .. }
        )
    }

    /// Texture sampling and fetch ops, which `is_reorder_barrier` keeps in place.
    fn is_sampler(&self) -> bool {
        matches!(
            self,
            Op::Sample2D { .. }
                | Op::Sample2DLod { .. }
                | Op::SampleCube { .. }
                | Op::TexelFetch2D { .. }
                | Op::SampleCubeLod { .. }
                | Op::Sample2DShadow { .. }
                | Op::Sample2DArray { .. }
                | Op::Sample2DArrayLod { .. }
                | Op::Sample3D { .. }
                | Op::Sample3DLod { .. }
                | Op::TexelFetch2DArray { .. }
                | Op::TexelFetch3D { .. }
        )
    }

    /// Ops that must survive dead-op elimination even when their writes are unread.
    fn is_root(&self) -> bool {
        matches!(
            self,
            Op::StoreOutput { .. }
                | Op::VecStoreOutput { .. }
                | Op::StoreRegIndexed { .. }
                | Op::Discard
                | Op::ReturnVec4 { .. }
                | Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
        )
    }

    /// Root ops that also write a register, so liveness can test a writer without a control-flow
    /// scan: every other root op reports `writes_any == false` and seeds on that path already.
    fn is_writing_root(&self) -> bool {
        matches!(
            self,
            Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// True when this op reads a register in `base..base + len`.
    fn reads_in_range(&self, base: u16, len: u32) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= in_query($r, base, len)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= span_hits_query($b, $n, base, len)
            };
        }
        op_reads!(self, one, range);
        hit
    }

    /// True when this op reads register `r`.
    fn reads_reg(&self, reg: u16) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= $r == reg
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= lane_has(reg, $b, $n)
            };
        }
        op_reads!(self, one, range);
        hit
    }

    /// True when this op writes a register in `base..base + len`.
    fn writes_in_range(&self, base: u16, len: u32) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= in_query($r, base, len)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= span_hits_query($b, $n, base, len)
            };
        }
        op_writes!(self, one, range);
        hit
    }

    /// True when this op writes register `r`.
    fn writes_reg(&self, reg: u16) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= $r == reg
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= lane_has(reg, $b, $n)
            };
        }
        op_writes!(self, one, range);
        hit
    }

    /// Largest `register + 1` this op reads, or zero when it reads none.
    fn max_read_end(&self) -> usize {
        let mut max = 0usize;
        macro_rules! one {
            ($r:expr) => {
                max = max.max(usize::from($r) + 1)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                max = max.max(span_max_end($b, $n))
            };
        }
        op_reads!(self, one, range);
        max
    }

    /// Largest `register + 1` this op writes, or zero when it writes none.
    fn max_write_end(&self) -> usize {
        let mut max = 0usize;
        macro_rules! one {
            ($r:expr) => {
                max = max.max(usize::from($r) + 1)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                max = max.max(span_max_end($b, $n))
            };
        }
        op_writes!(self, one, range);
        max
    }

    /// Marks every register this op reads in `flags`.
    fn mark_reads_into(&self, flags: &mut [bool], value: bool) {
        macro_rules! one {
            ($r:expr) => {
                mark_reg(flags, $r, value)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                mark_span(flags, $b, $n, value)
            };
        }
        op_reads!(self, one, range);
    }

    /// Marks every register this op writes in `flags`.
    fn mark_writes_into(&self, flags: &mut [bool], value: bool) {
        macro_rules! one {
            ($r:expr) => {
                mark_reg(flags, $r, value)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                mark_span(flags, $b, $n, value)
            };
        }
        op_writes!(self, one, range);
    }

    /// Counts every register this op reads in `counts`.
    fn bump_reads_into(&self, counts: &mut [u32]) {
        macro_rules! one {
            ($r:expr) => {
                bump_reg(counts, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                bump_span(counts, $b, $n)
            };
        }
        op_reads!(self, one, range);
    }

    /// Counts every register this op writes in `counts`.
    fn bump_writes_into(&self, counts: &mut [u32]) {
        macro_rules! one {
            ($r:expr) => {
                bump_reg(counts, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                bump_span(counts, $b, $n)
            };
        }
        op_writes!(self, one, range);
    }

    /// Appends every register this op reads to `out`, in lane order.
    fn collect_reads(&self, out: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                out.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                push_span(out, $b, $n)
            };
        }
        op_reads!(self, one, range);
    }

    /// Appends every register this op writes to `out`, in lane order.
    fn collect_writes(&self, out: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                out.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                push_span(out, $b, $n)
            };
        }
        op_writes!(self, one, range);
    }

    /// Records every read/write site of this op in the adjacency fill pass.
    fn fill_sites<const WRITES: bool>(&self, cursor: &mut [u32], idx: &mut [u32], site: u32) {
        macro_rules! one {
            ($r:expr) => {
                fill_site(cursor, idx, $r, site)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    fill_site(cursor, idx, $b.wrapping_add(k as u16), site);
                }
            };
        }
        if WRITES {
            op_writes!(self, one, range);
        } else {
            op_reads!(self, one, range);
        }
    }

    /// Marks every register this op reads live and queues newly live registers.
    fn mark_live_reads(&self, live: &mut [bool], queue: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                mark_live_reg(live, queue, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    mark_live_reg(live, queue, $b.wrapping_add(k as u16));
                }
            };
        }
        op_reads!(self, one, range);
    }

    /// Marks every register this op writes tainted and queues newly tainted registers.
    fn mark_tainted_writes(&self, tainted: &mut [bool], queue: &mut Vec<u16>, count: &mut usize) {
        macro_rules! one {
            ($r:expr) => {
                taint_reg(tainted, queue, count, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    taint_reg(tainted, queue, count, $b.wrapping_add(k as u16));
                }
            };
        }
        op_writes!(self, one, range);
    }

    /// True when every register this op reads is set in `flags`.
    fn all_reads_in(&self, flags: &[bool]) -> bool {
        let mut all = true;
        macro_rules! one {
            ($r:expr) => {
                all &= flags.get($r as usize).copied().unwrap_or(false)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    let r = $b.wrapping_add(k as u16);
                    all &= flags.get(r as usize).copied().unwrap_or(false);
                }
            };
        }
        op_reads!(self, one, range);
        all
    }

    /// True when this op writes at least one register.
    fn writes_any(&self) -> bool {
        !matches!(
            *self,
            Op::StoreOutput { .. }
                | Op::VecStoreOutput { .. }
                | Op::Jump { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::LoopEnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
                | Op::Discard
                | Op::UniformSpan { .. }
                | Op::ReturnVec4 { .. }
        )
    }

    #[allow(dead_code)]
    fn for_each_read(&self, mut f: impl FnMut(u16)) {
        self.visit_reads(&mut f);
    }

    fn visit_reads(&self, f: &mut impl FnMut(u16)) {
        match *self {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. } => f(src),
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. } => {
                f(a);
                f(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::ExitIfCmp { a, b, flag: c, .. } => {
                f(a);
                f(b);
                f(c);
            }
            Op::ExitIf { cond, flag, .. } => {
                f(cond);
                f(flag);
            }
            Op::EndIfExit { flag, .. } => f(flag),
            Op::Select { cond, t, f: fv, .. } => {
                f(cond);
                f(t);
                f(fv);
            }
            Op::Dot3 { a, b, .. } | Op::Cross3 { a, b, .. } => {
                for k in 0..3u16 {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::Reflect3 { i, n, .. } => {
                for k in 0..3u16 {
                    f(i.wrapping_add(k));
                    f(n.wrapping_add(k));
                }
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                for k in 0..u16::from(count) {
                    for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                        f(if flags & bit != 0 {
                            base
                        } else {
                            base.wrapping_add(k)
                        });
                    }
                }
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                count,
                ..
            } => {
                if score != u16::MAX {
                    f(score);
                    for k in 0..3u16 {
                        f(dst.wrapping_add(k));
                    }
                }
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                for k in 0..u16::from(count).saturating_mul(3) {
                    f(base.wrapping_add(k));
                }
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                for k in 0..u16::from(count).saturating_mul(3) {
                    f(base.wrapping_add(k));
                }
            }
            Op::Step { edge, x, .. } => {
                f(edge);
                f(x);
            }
            Op::MaskedClearIf { dst, cond } => {
                f(dst);
                f(cond);
            }
            Op::Norm3 { src, .. } => {
                for k in 0..3u16 {
                    f(src.wrapping_add(k));
                }
            }
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => {
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::VecFmaddS { count, a, s, c, .. }
            | Op::VecMaskedFmaddS { count, a, s, c, .. }
            | Op::VecFmsubS { count, a, s, c, .. } => {
                f(s);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(c.wrapping_add(k));
                }
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                    f(c.wrapping_add(k));
                }
            }
            Op::VecSelect {
                count,
                cond,
                t,
                f: fv,
                ..
            } => {
                f(cond);
                for k in 0..u16::from(count) {
                    f(t.wrapping_add(k));
                    f(fv.wrapping_add(k));
                }
            }
            Op::VecBinS { count, a, s, .. } => {
                f(s);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                }
            }
            Op::VecBin { count, a, b, .. } => {
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::VecStoreOutput { src, count, .. } => {
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => f(cond),
            Op::LoadUniformIndexed { idx, .. } => f(idx),
            Op::StoreRegIndexed {
                idx,
                src,
                base,
                stride,
                len,
            } => {
                f(idx);
                f(src);
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    f(base.wrapping_add(k as u16));
                }
            }
            Op::LoadRegIndexed {
                idx,
                base,
                stride,
                len,
                ..
            } => {
                f(idx);
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    f(base.wrapping_add(k as u16));
                }
            }
            Op::Sample2D { u, v, .. } => {
                f(u);
                f(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                f(u);
                f(v);
                f(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                f(x);
                f(y);
                f(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                f(x);
                f(y);
                f(lod);
            }
            Op::TextureSize2D { lod, .. } => f(lod),
            Op::ReturnVec4 { src } => {
                for k in 0..4u16 {
                    f(src.wrapping_add(k));
                }
            }
            Op::SampleCubeLod { dir, lod, .. } => {
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                f(lod);
            }
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                f(u);
                f(v);
                f(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                f(u);
                f(v);
                f(layer);
            }
            Op::Sample2DArrayLod { uvl, lod, .. } => {
                for k in 0..3u16 {
                    f(uvl.wrapping_add(k));
                }
                f(lod);
            }
            Op::Sample3D { u, v, w, .. } => {
                f(u);
                f(v);
                f(w);
            }
            Op::Sample3DLod { uvw, lod, .. } => {
                for k in 0..3u16 {
                    f(uvw.wrapping_add(k));
                }
                f(lod);
            }
            Op::TexelFetch2DArray { xyl, lod, .. } => {
                for k in 0..3u16 {
                    f(xyl.wrapping_add(k));
                }
                f(lod);
            }
            Op::TexelFetch3D { xyz, lod, .. } => {
                for k in 0..3u16 {
                    f(xyz.wrapping_add(k));
                }
                f(lod);
            }
            Op::TextureSize3D { lod, .. } => f(lod),
            Op::BitUn { src, .. } => f(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                f(val);
                f(offset);
                f(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                f(base);
                f(insert);
                f(offset);
                f(bits);
            }
            Op::VecMixS { count, a, b, t, .. } => {
                f(t);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::VecClampS {
                count, src, lo, hi, ..
            } => {
                f(lo);
                f(hi);
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::UniformSpan { .. } => {}
            Op::LoadBuiltin { .. }
            | Op::LoadInput { .. }
            | Op::VecLoadInput { .. }
            | Op::LoadConst { .. }
            | Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    }

    /// Visits every register this op writes (masked writes included).
    pub(crate) fn for_each_write(&self, mut f: impl FnMut(u16)) {
        self.visit_writes(&mut f);
    }

    fn visit_writes(&self, f: &mut impl FnMut(u16)) {
        match *self {
            Op::LoadBuiltin { dst, .. }
            | Op::LoadInput { dst, .. }
            | Op::LoadUniformIndexed { dst, .. }
            | Op::LoadRegIndexed { dst, .. }
            | Op::LoadConst { dst, .. }
            | Op::Mov { dst, .. }
            | Op::MaskedMov { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Mod { dst, .. }
            | Op::FloorMod { dst, .. }
            | Op::Neg { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::BitCast { dst, .. }
            | Op::Dot3 { dst, .. }
            | Op::Lt { dst, .. }
            | Op::Le { dst, .. }
            | Op::Gt { dst, .. }
            | Op::Ge { dst, .. }
            | Op::Eq { dst, .. }
            | Op::Ne { dst, .. }
            | Op::Step { dst, .. }
            | Op::And { dst, .. }
            | Op::Or { dst, .. }
            | Op::Not { dst, .. }
            | Op::Select { dst, .. }
            | Op::Sin { dst, .. }
            | Op::Cos { dst, .. }
            | Op::Tan { dst, .. }
            | Op::Asin { dst, .. }
            | Op::Acos { dst, .. }
            | Op::Atan { dst, .. }
            | Op::Sinh { dst, .. }
            | Op::Cosh { dst, .. }
            | Op::Tanh { dst, .. }
            | Op::Sqrt { dst, .. }
            | Op::Rsqrt { dst, .. }
            | Op::Abs { dst, .. }
            | Op::Floor { dst, .. }
            | Op::Fract { dst, .. }
            | Op::Exp { dst, .. }
            | Op::Exp2 { dst, .. }
            | Op::Log { dst, .. }
            | Op::Log2 { dst, .. }
            | Op::Sign { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Round { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::DfDx { dst, .. }
            | Op::DfDy { dst, .. }
            | Op::Fwidth { dst, .. }
            | Op::MaskedAdd { dst, .. }
            | Op::MaskedSub { dst, .. }
            | Op::MaskedMul { dst, .. }
            | Op::MaskedMulAdd { dst, .. }
            | Op::MaskedClearIf { dst, .. }
            | Op::ReduceDot3 { dst, .. }
            | Op::BitUn { dst, .. }
            | Op::BitfieldExtract { dst, .. }
            | Op::BitfieldInsert { dst, .. }
            | Op::ExitIf { flag: dst, .. }
            | Op::ExitIfCmp { flag: dst, .. }
            | Op::EndIfExit { flag: dst, .. } => f(dst),
            Op::SinCos {
                dst_sin, dst_cos, ..
            } => {
                f(dst_sin);
                f(dst_cos);
            }
            Op::Cross3 { dst, .. } | Op::Norm3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Reflect3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Smoothstep { dst, count, .. } => {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::ArgDot3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::VecMov { count, dst, .. }
            | Op::VecLoadInput { count, dst, .. }
            | Op::VecMaskedMov { count, dst, .. }
            | Op::VecBin { count, dst, .. }
            | Op::VecBinS { count, dst, .. }
            | Op::VecUn { count, dst, .. }
            | Op::VecFmaddS { count, dst, .. }
            | Op::VecMaskedFmaddS { count, dst, .. }
            | Op::VecFmadd { count, dst, .. }
            | Op::VecFmsubS { count, dst, .. }
            | Op::VecSelect { count, dst, .. }
            | Op::VecMixS { count, dst, .. }
            | Op::VecClampS { count, dst, .. } => {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Sample2D { dst, .. }
            | Op::Sample2DLod { dst, .. }
            | Op::SampleCube { dst, .. }
            | Op::TexelFetch2D { dst, .. }
            | Op::SampleCubeLod { dst, .. }
            | Op::Sample2DArray { dst, .. }
            | Op::Sample2DArrayLod { dst, .. }
            | Op::Sample3D { dst, .. }
            | Op::Sample3DLod { dst, .. }
            | Op::TexelFetch2DArray { dst, .. }
            | Op::TexelFetch3D { dst, .. } => {
                for k in 0..4u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Sample2DShadow { dst, .. } => f(dst),
            Op::TextureSize2D { dst, .. } => {
                f(dst);
                f(dst.wrapping_add(1));
            }
            Op::TextureSize3D { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(base.wrapping_add(k as u16));
                }
            }
            Op::StoreOutput { .. }
            | Op::VecStoreOutput { .. }
            | Op::Jump { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard
            | Op::UniformSpan { .. }
            | Op::ReturnVec4 { .. } => {}
        }
    }

    /// Visits operands that name one register (never the base of a contiguous range), returning
    /// whether a map rewrote one.
    fn for_each_scalar_read_mut(&mut self, f: &mut ScalarReadState<'_>) -> bool {
        f.changed = false;
        self.visit_scalar_reads_mut(f);
        f.changed
    }

    #[inline(never)]
    fn visit_scalar_reads_mut(&mut self, f: &mut ScalarReadState<'_>) {
        match self {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. } => f.map(src),
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. } => {
                f.map(a);
                f.map(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. } => {
                f.map(a);
                f.map(b);
                f.map(c);
            }
            // `flag` is read-modify-write on the exit gates: rewriting the read would retarget
            // the write, turning a loop's re-arm into a write to the copied constant.
            Op::ExitIfCmp { a, b, .. } => {
                f.map(a);
                f.map(b);
            }
            Op::ExitIf { cond, .. } => f.map(cond),
            Op::EndIfExit { .. } => {}
            Op::Select { cond, t, f: fv, .. } => {
                f.map(cond);
                f.map(t);
                f.map(fv);
            }
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => f.map(cond),
            Op::LoadUniformIndexed { idx, .. } | Op::LoadRegIndexed { idx, .. } => f.map(idx),
            Op::StoreRegIndexed { idx, src, .. } => {
                f.map(idx);
                f.map(src);
            }
            Op::Sample2D { u, v, .. } => {
                f.map(u);
                f.map(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                f.map(u);
                f.map(v);
                f.map(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                f.map(x);
                f.map(y);
                f.map(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                f.map(x);
                f.map(y);
                f.map(lod);
            }
            Op::TextureSize2D { lod, .. } => f.map(lod),
            Op::SampleCubeLod { lod, .. } => f.map(lod),
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                f.map(u);
                f.map(v);
                f.map(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                f.map(u);
                f.map(v);
                f.map(layer);
            }
            Op::Sample2DArrayLod { lod, .. } => f.map(lod),
            Op::Sample3D { u, v, w, .. } => {
                f.map(u);
                f.map(v);
                f.map(w);
            }
            Op::Sample3DLod { lod, .. } => f.map(lod),
            Op::TexelFetch2DArray { lod, .. } => f.map(lod),
            Op::TexelFetch3D { lod, .. } => f.map(lod),
            Op::TextureSize3D { lod, .. } => f.map(lod),
            Op::BitUn { src, .. } => f.map(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                f.map(val);
                f.map(offset);
                f.map(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                f.map(base);
                f.map(insert);
                f.map(offset);
                f.map(bits);
            }
            Op::VecMixS { t, .. } => f.map(t),
            Op::Smoothstep {
                x, e0, e1, flags, ..
            } => {
                for (r, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    if *flags & bit != 0 {
                        f.map(r);
                    }
                }
            }
            Op::VecClampS { lo, hi, .. } => {
                f.map(lo);
                f.map(hi);
            }
            Op::VecBinS { s, .. }
            | Op::VecFmaddS { s, .. }
            | Op::VecMaskedFmaddS { s, .. }
            | Op::VecFmsubS { s, .. } => f.map(s),
            Op::VecSelect { cond, .. } => f.map(cond),
            Op::ArgDot3 { score, .. } => {
                if *score != u16::MAX {
                    f.map(score);
                }
            }
            Op::Step { edge, x, .. } => {
                f.map(edge);
                f.map(x);
            }
            Op::MaskedClearIf { cond, .. } => f.map(cond),
            _ => {}
        }
    }

    /// Visits each multi-register operand as `(base, len)`.
    fn for_each_range(&self, mut f: impl FnMut(u16, usize)) {
        self.visit_ranges(&mut f);
    }

    #[inline(never)]
    fn visit_ranges(&self, f: &mut dyn FnMut(u16, usize)) {
        match *self {
            Op::Dot3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                count,
                score,
                ..
            } => {
                if score != u16::MAX {
                    f(dst, 3);
                }
                f(dir, 3);
                f(base, 3 * usize::from(count));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(count));
            }
            Op::Cross3 { dst, a, b } => {
                f(dst, 3);
                f(a, 3);
                f(b, 3);
            }
            Op::Norm3 { dst, src } => {
                f(dst, 3);
                f(src, 3);
            }
            Op::Reflect3 { dst, i, n } => {
                f(dst, 3);
                f(i, 3);
                f(n, 3);
            }
            Op::Smoothstep {
                dst,
                x,
                e0,
                e1,
                count,
                flags,
            } => {
                let n = usize::from(count);
                f(dst, n);
                for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    f(base, if flags & bit != 0 { 1 } else { n });
                }
            }
            Op::VecMov { count, dst, src }
            | Op::VecMaskedMov { count, dst, src }
            | Op::VecUn {
                count, dst, src, ..
            } => {
                f(dst, usize::from(count));
                f(src, usize::from(count));
            }
            Op::VecFmaddS {
                count, dst, a, c, ..
            }
            | Op::VecMaskedFmaddS {
                count, dst, a, c, ..
            }
            | Op::VecFmsubS {
                count, dst, a, c, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(c, usize::from(count));
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
                f(c, usize::from(count));
            }
            Op::VecSelect {
                count,
                dst,
                t,
                f: fv,
                ..
            } => {
                f(dst, usize::from(count));
                f(t, usize::from(count));
                f(fv, usize::from(count));
            }
            Op::VecBinS { count, dst, a, .. } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
            }
            Op::VecBin {
                count, dst, a, b, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
            }
            Op::VecLoadInput { count, dst, .. } => f(dst, usize::from(count)),
            Op::VecStoreOutput { count, src, .. } => f(src, usize::from(count)),
            Op::Sample2D { dst, .. }
            | Op::Sample2DLod { dst, .. }
            | Op::SampleCube { dst, .. }
            | Op::TexelFetch2D { dst, .. }
            | Op::Sample2DArray { dst, .. }
            | Op::Sample3D { dst, .. } => f(dst, 4),
            Op::SampleCubeLod { dst, dir, .. } => {
                f(dst, 4);
                f(dir, 3);
            }
            Op::Sample2DArrayLod { dst, uvl, .. } => {
                f(dst, 4);
                f(uvl, 3);
            }
            Op::Sample3DLod { dst, uvw, .. } => {
                f(dst, 4);
                f(uvw, 3);
            }
            Op::TexelFetch2DArray { dst, xyl, .. } => {
                f(dst, 4);
                f(xyl, 3);
            }
            Op::TexelFetch3D { dst, xyz, .. } => {
                f(dst, 4);
                f(xyz, 3);
            }
            Op::Sample2DShadow { dst, .. } => f(dst, 1),
            Op::TextureSize2D { dst, .. } => f(dst, 2),
            Op::TextureSize3D { dst, .. } => f(dst, 3),
            Op::VecMixS {
                count, dst, a, b, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
            }
            Op::VecClampS {
                count, dst, src, ..
            } => {
                f(dst, usize::from(count));
                f(src, usize::from(count));
            }
            Op::ReturnVec4 { src } => f(src, 4),
            Op::LoadRegIndexed {
                base, stride, len, ..
            }
            | Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                let size = (len as usize).saturating_mul(stride as usize);
                if size > 0 {
                    f(base, size);
                }
            }
            _ => {}
        }
    }

    /// Visits each multi-register operand that is only read, as `(&mut base, len)`.
    fn for_each_read_range_mut(&mut self, mut f: impl FnMut(&mut u16, usize)) {
        self.visit_read_ranges_mut(&mut f);
    }

    #[inline(never)]
    fn visit_read_ranges_mut(&mut self, f: &mut dyn FnMut(&mut u16, usize)) {
        match self {
            Op::Dot3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::ArgDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(*count));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(*count));
            }
            Op::Cross3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::Norm3 { src, .. } => f(src, 3),
            Op::Reflect3 { i, n, .. } => {
                f(i, 3);
                f(n, 3);
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = usize::from(*count);
                for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    f(base, if *flags & bit != 0 { 1 } else { n });
                }
            }
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => f(src, usize::from(*count)),
            Op::VecBinS { count, a, .. } => f(a, usize::from(*count)),
            Op::VecBin { count, a, b, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
            }
            Op::VecFmaddS { count, a, c, .. }
            | Op::VecMaskedFmaddS { count, a, c, .. }
            | Op::VecFmsubS { count, a, c, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(c, n);
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
                f(c, n);
            }
            Op::VecSelect {
                count, t, f: fv, ..
            } => {
                let n = usize::from(*count);
                f(t, n);
                f(fv, n);
            }
            Op::VecStoreOutput { count, src, .. } => f(src, usize::from(*count)),
            Op::ReturnVec4 { src } => f(src, 4),
            Op::SampleCubeLod { dir, .. } => f(dir, 3),
            Op::Sample2DArrayLod { uvl, .. } => f(uvl, 3),
            Op::Sample3DLod { uvw, .. } => f(uvw, 3),
            Op::TexelFetch2DArray { xyl, .. } => f(xyl, 3),
            Op::TexelFetch3D { xyz, .. } => f(xyz, 3),
            Op::VecMixS { count, a, b, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
            }
            Op::VecClampS { count, src, .. } => f(src, usize::from(*count)),
            _ => {}
        }
    }

    /// Replaces every register operand, including the base of a range, with `f(r)`.
    fn map_regs(&mut self, f: impl Fn(u16) -> u16) {
        match self {
            Op::LoadBuiltin { dst, .. } | Op::LoadInput { dst, .. } => *dst = f(*dst),
            Op::VecLoadInput { dst, .. } => *dst = f(*dst),
            Op::VecStoreOutput { src, .. } => *src = f(*src),
            Op::LoadConst { dst, .. } => *dst = f(*dst),
            Op::LoadUniformIndexed { dst, idx, .. } => {
                *dst = f(*dst);
                *idx = f(*idx);
            }
            Op::LoadRegIndexed { dst, idx, base, .. } => {
                *dst = f(*dst);
                *idx = f(*idx);
                *base = f(*base);
            }
            Op::StoreRegIndexed { base, idx, src, .. } => {
                *base = f(*base);
                *idx = f(*idx);
                *src = f(*src);
            }
            Op::StoreOutput { src, .. } => *src = f(*src),
            Op::Mov { dst, src }
            | Op::Neg { dst, src }
            | Op::Norm3 { dst, src }
            | Op::VecMov { dst, src, .. }
            | Op::VecUn { dst, src, .. }
            | Op::Not { dst, src }
            | Op::Sin { dst, src }
            | Op::Cos { dst, src }
            | Op::Tan { dst, src }
            | Op::Asin { dst, src }
            | Op::Acos { dst, src }
            | Op::Atan { dst, src }
            | Op::Sinh { dst, src }
            | Op::Cosh { dst, src }
            | Op::Tanh { dst, src }
            | Op::Sqrt { dst, src }
            | Op::Rsqrt { dst, src }
            | Op::Abs { dst, src }
            | Op::Floor { dst, src }
            | Op::Fract { dst, src }
            | Op::Exp { dst, src }
            | Op::Exp2 { dst, src }
            | Op::Log { dst, src }
            | Op::Log2 { dst, src }
            | Op::Sign { dst, src }
            | Op::Trunc { dst, src }
            | Op::Ceil { dst, src }
            | Op::Round { dst, src }
            | Op::DfDx { dst, src }
            | Op::DfDy { dst, src }
            | Op::Fwidth { dst, src }
            | Op::MaskedMov { dst, src }
            | Op::BitCast { dst, src, .. }
            | Op::VecMaskedMov { dst, src, .. } => {
                *dst = f(*dst);
                *src = f(*src);
            }
            Op::Add { dst, a, b }
            | Op::Sub { dst, a, b }
            | Op::Mul { dst, a, b }
            | Op::Div { dst, a, b }
            | Op::Mod { dst, a, b }
            | Op::Dot3 { dst, a, b }
            | Op::Cross3 { dst, a, b }
            | Op::VecBin { dst, a, b, .. }
            | Op::BitBin { dst, a, b, .. }
            | Op::Lt { dst, a, b }
            | Op::Le { dst, a, b }
            | Op::Gt { dst, a, b }
            | Op::Ge { dst, a, b }
            | Op::Eq { dst, a, b }
            | Op::Ne { dst, a, b }
            | Op::And { dst, a, b }
            | Op::Or { dst, a, b }
            | Op::Min { dst, a, b }
            | Op::Max { dst, a, b }
            | Op::Pow { dst, a, b }
            | Op::Atan2 { dst, y: a, x: b }
            | Op::FloorMod { dst, a, b }
            | Op::MaskedAdd { dst, a, b }
            | Op::MaskedSub { dst, a, b }
            | Op::MaskedMul { dst, a, b }
            | Op::VecBinS { dst, a, s: b, .. }
            | Op::Step { dst, edge: a, x: b } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                ..
            } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *base = f(*base);
                if *score != u16::MAX {
                    *score = f(*score);
                }
            }
            Op::ReduceDot3 { dst, dir, base, .. } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *base = f(*base);
            }
            Op::MaskedClearIf { dst, cond } => {
                *dst = f(*dst);
                *cond = f(*cond);
            }
            Op::MulAdd { dst, a, b, c }
            | Op::MaskedMulAdd { dst, a, b, c }
            | Op::Clamp {
                dst,
                x: a,
                lo: b,
                hi: c,
            }
            | Op::VecFmaddS {
                dst, a, s: b, c, ..
            }
            | Op::VecMaskedFmaddS {
                dst, a, s: b, c, ..
            }
            | Op::VecFmadd { dst, a, b, c, .. }
            | Op::VecFmsubS {
                dst, a, s: b, c, ..
            } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
            }
            Op::SinCos {
                dst_sin,
                dst_cos,
                src,
            } => {
                *dst_sin = f(*dst_sin);
                *dst_cos = f(*dst_cos);
                *src = f(*src);
            }
            Op::Select {
                dst,
                cond,
                t,
                f: fv,
            }
            | Op::VecSelect {
                dst,
                cond,
                t,
                f: fv,
                ..
            } => {
                *dst = f(*dst);
                *cond = f(*cond);
                *t = f(*t);
                *fv = f(*fv);
            }
            Op::Sample2D { dst, u, v, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
            }
            Op::Sample2DLod { dst, u, v, lod, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *lod = f(*lod);
            }
            Op::SampleCube { dst, x, y, z, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *y = f(*y);
                *z = f(*z);
            }
            Op::TexelFetch2D { dst, x, y, lod, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *y = f(*y);
                *lod = f(*lod);
            }
            Op::TextureSize2D { dst, lod, .. } => {
                *dst = f(*dst);
                *lod = f(*lod);
            }
            Op::SampleCubeLod { dst, dir, lod, .. } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *lod = f(*lod);
            }
            Op::Sample2DShadow {
                dst, u, v, ref_z, ..
            } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *ref_z = f(*ref_z);
            }
            Op::Sample2DArray {
                dst, u, v, layer, ..
            } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *layer = f(*layer);
            }
            Op::Sample2DArrayLod { dst, uvl, lod, .. } => {
                *dst = f(*dst);
                *uvl = f(*uvl);
                *lod = f(*lod);
            }
            Op::Sample3D { dst, u, v, w, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *w = f(*w);
            }
            Op::Sample3DLod { dst, uvw, lod, .. } => {
                *dst = f(*dst);
                *uvw = f(*uvw);
                *lod = f(*lod);
            }
            Op::TexelFetch2DArray { dst, xyl, lod, .. } => {
                *dst = f(*dst);
                *xyl = f(*xyl);
                *lod = f(*lod);
            }
            Op::TexelFetch3D { dst, xyz, lod, .. } => {
                *dst = f(*dst);
                *xyz = f(*xyz);
                *lod = f(*lod);
            }
            Op::TextureSize3D { dst, lod, .. } => {
                *dst = f(*dst);
                *lod = f(*lod);
            }
            Op::BitUn { dst, src, .. } => {
                *dst = f(*dst);
                *src = f(*src);
            }
            Op::BitfieldExtract {
                dst,
                val,
                offset,
                bits,
                ..
            } => {
                *dst = f(*dst);
                *val = f(*val);
                *offset = f(*offset);
                *bits = f(*bits);
            }
            Op::BitfieldInsert {
                dst,
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                *dst = f(*dst);
                *base = f(*base);
                *insert = f(*insert);
                *offset = f(*offset);
                *bits = f(*bits);
            }
            Op::VecMixS { dst, a, b, t, .. } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
                *t = f(*t);
            }
            Op::VecClampS {
                dst, src, lo, hi, ..
            } => {
                *dst = f(*dst);
                *src = f(*src);
                *lo = f(*lo);
                *hi = f(*hi);
            }
            Op::Smoothstep { dst, x, e0, e1, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *e0 = f(*e0);
                *e1 = f(*e1);
            }
            Op::Reflect3 { dst, i, n } => {
                *dst = f(*dst);
                *i = f(*i);
                *n = f(*n);
            }
            Op::UniformSpan { .. } => {}
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => *cond = f(*cond),
            Op::LoopLt { a, b, .. } | Op::IfCmp { a, b, .. } => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::LoopLtAnd { a, b, flag, .. } | Op::ExitIfCmp { a, b, flag, .. } => {
                *a = f(*a);
                *b = f(*b);
                *flag = f(*flag);
            }
            Op::ExitIf { cond, flag, .. } => {
                *cond = f(*cond);
                *flag = f(*flag);
            }
            Op::EndIfExit { flag, .. } => *flag = f(*flag),
            Op::ReturnVec4 { src } => *src = f(*src),
            Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    }

    /// False for masked writes and dynamic stores, which keep the inactive lanes' old values.
    fn writes_all_lanes(&self) -> bool {
        !matches!(
            self,
            Op::MaskedMov { .. }
                | Op::MaskedAdd { .. }
                | Op::MaskedSub { .. }
                | Op::MaskedMul { .. }
                | Op::MaskedMulAdd { .. }
                | Op::MaskedClearIf { .. }
                | Op::VecMaskedMov { .. }
                | Op::VecMaskedFmaddS { .. }
                | Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// The op writing its result to `to` instead, if it is pure with a single destination.
    fn retargeted(mut self, to: u16) -> Option<Op> {
        match &mut self {
            Op::Mov { dst, .. }
            | Op::Neg { dst, .. }
            | Op::Sin { dst, .. }
            | Op::Cos { dst, .. }
            | Op::Tan { dst, .. }
            | Op::Asin { dst, .. }
            | Op::Acos { dst, .. }
            | Op::Atan { dst, .. }
            | Op::Sinh { dst, .. }
            | Op::Cosh { dst, .. }
            | Op::Tanh { dst, .. }
            | Op::Sqrt { dst, .. }
            | Op::Rsqrt { dst, .. }
            | Op::Abs { dst, .. }
            | Op::Floor { dst, .. }
            | Op::Fract { dst, .. }
            | Op::Exp { dst, .. }
            | Op::Exp2 { dst, .. }
            | Op::Log { dst, .. }
            | Op::Log2 { dst, .. }
            | Op::Sign { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Round { dst, .. }
            | Op::FloorMod { dst, .. }
            | Op::Mod { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::Dot3 { dst, .. } => *dst = to,
            _ => return None,
        }
        Some(self)
    }

    /// The masked form of this op writing to `to`, if the VM has one.
    fn masked_into(self, to: u16) -> Option<Op> {
        match self {
            Op::Add { a, b, .. } => Some(Op::MaskedAdd { dst: to, a, b }),
            Op::Sub { a, b, .. } => Some(Op::MaskedSub { dst: to, a, b }),
            Op::Mul { a, b, .. } => Some(Op::MaskedMul { dst: to, a, b }),
            Op::MulAdd { a, b, c, .. } => Some(Op::MaskedMulAdd { dst: to, a, b, c }),
            _ => None,
        }
    }

    /// Pure ALU with no loads, memory access, sampling, or derivatives.
    fn is_pure_hoistable(&self) -> bool {
        matches!(
            self,
            Op::Mov { .. }
                | Op::Neg { .. }
                | Op::Not { .. }
                | Op::Sin { .. }
                | Op::Cos { .. }
                | Op::SinCos { .. }
                | Op::Tan { .. }
                | Op::Asin { .. }
                | Op::Acos { .. }
                | Op::Atan { .. }
                | Op::Sinh { .. }
                | Op::Cosh { .. }
                | Op::Tanh { .. }
                | Op::Sqrt { .. }
                | Op::Rsqrt { .. }
                | Op::Abs { .. }
                | Op::Floor { .. }
                | Op::Fract { .. }
                | Op::Exp { .. }
                | Op::Exp2 { .. }
                | Op::Log { .. }
                | Op::Log2 { .. }
                | Op::Sign { .. }
                | Op::Trunc { .. }
                | Op::Ceil { .. }
                | Op::Round { .. }
                | Op::FloorMod { .. }
                | Op::Mod { .. }
                | Op::BitBin { .. }
                | Op::Add { .. }
                | Op::Sub { .. }
                | Op::Mul { .. }
                | Op::MulAdd { .. }
                | Op::Div { .. }
                | Op::Min { .. }
                | Op::Max { .. }
                | Op::Clamp { .. }
                | Op::Pow { .. }
                | Op::Atan2 { .. }
                | Op::Dot3 { .. }
                | Op::Cross3 { .. }
                | Op::Norm3 { .. }
                | Op::Smoothstep { .. }
                | Op::Reflect3 { .. }
                | Op::Lt { .. }
                | Op::Le { .. }
                | Op::Gt { .. }
                | Op::Ge { .. }
                | Op::Eq { .. }
                | Op::Ne { .. }
                | Op::Step { .. }
                | Op::And { .. }
                | Op::Or { .. }
                | Op::Select { .. }
                | Op::BitUn { .. }
                | Op::BitfieldExtract { .. }
                | Op::BitfieldInsert { .. }
                | Op::VecMixS { .. }
                | Op::VecClampS { .. }
        )
    }
}

#[inline(never)]
fn collect_jump_targets(ops: &[Op]) -> Vec<bool> {
    let mut targets = Vec::new();
    fill_jump_targets(ops, &mut targets);
    targets
}

/// Fills `targets` with one flag per op plus a trailing slot, for the ops a jump can enter.
#[inline(never)]
fn fill_jump_targets(ops: &[Op], targets: &mut Vec<bool>) {
    targets.clear();
    targets.resize(ops.len() + 1, false);
    for op in ops {
        if let Some(t) = op.jump_target() {
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
        }
    }
}

/// Marks jump targets in `targets`, control ops in `control` and whether a copy op exists,
/// sizing each table lazily so a branch-free stream fills neither.
fn scan_targets_and_control(
    ops: &[Op],
    targets: &mut Vec<bool>,
    control: &mut Vec<bool>,
) -> (bool, bool, bool) {
    targets.clear();
    control.clear();
    let mut has_targets = false;
    let mut has_control = false;
    let mut has_copy = false;
    for (i, op) in ops.iter().enumerate() {
        if !has_copy && matches!(op, Op::Mov { .. } | Op::VecMov { .. }) {
            has_copy = true;
        }
        if let Some(t) = op.jump_target() {
            if !has_targets {
                targets.resize(ops.len() + 1, false);
                has_targets = true;
            }
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        } else if matches!(op, Op::MaskPop | Op::ReturnVec4 { .. }) {
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        }
    }
    (has_targets, has_control, has_copy)
}

fn remap_targets(ops: &mut [Op], remap: &[u32]) {
    for op in ops {
        op.remap_target(remap);
    }
}

/// Compressed per-register adjacency: `range(r)` is the op indices touching register `r`. One
/// instance is reused by every pass that needs it, so a compile does not allocate a fresh index
/// per `RegRefs` build (`dlmalloc` keeps freed wasm heap chunks live).
#[derive(Default)]
struct Adjacency {
    off: Vec<u32>,
    idx: Vec<u32>,
    /// Fill cursor, the running copy of `off` the second pass writes through.
    cursor: Vec<u32>,
}

impl Adjacency {
    /// One counting pass and one fill pass, specialized on direction so the per-op branch and
    /// unused operand table fold out of each build.
    #[inline(never)]
    fn build<const WRITES: bool>(&mut self, ops: &[Op], num_regs: usize) {
        self.off.clear();
        self.off.resize(num_regs + 1, 0);
        {
            let off = &mut self.off[1..];
            for op in ops {
                if WRITES {
                    op.bump_writes_into(off);
                } else {
                    op.bump_reads_into(off);
                }
            }
        }
        for i in 0..num_regs {
            self.off[i + 1] += self.off[i];
        }
        let total = self.off.get(num_regs).copied().unwrap_or(0) as usize;
        self.idx.clear();
        self.idx.resize(total, 0);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.off);
        let cursor = &mut self.cursor;
        let idx = &mut self.idx;
        for (i, op) in ops.iter().enumerate() {
            op.fill_sites::<WRITES>(cursor, idx, i as u32);
        }
    }

    /// Op indices touching `r`, in program order.
    fn range(&self, r: u16) -> &[u32] {
        let r = r as usize;
        match (self.off.get(r), self.off.get(r + 1)) {
            (Some(&lo), Some(&hi)) => self.idx.get(lo as usize..hi as usize).unwrap_or(&[]),
            _ => &[],
        }
    }
}

/// Per-register read and write sites, built in one linear pass so a pass can ask "who touches
/// this register" without rescanning the whole stream. Reused across passes.
#[derive(Default)]
struct RegRefs {
    reads: Adjacency,
    writes: Adjacency,
    /// Whether each op writes any register, in range or not.
    writes_any: Vec<bool>,
    /// Per-register writer chains `liveness` builds in one pass over the stream.
    write_ops: Vec<u32>,
    write_next: Vec<u32>,
    write_head: Vec<u32>,
    /// Reused liveness scratch: live registers, kept ops, and the work queue.
    live: Vec<bool>,
    keep: Vec<bool>,
    queue: Vec<u16>,
}

impl RegRefs {
    /// Writes-only index for the dead-op sweep, which asks only "who writes this register" and
    /// never consults the read side, so it skips both read passes.
    fn rebuild_writes(&mut self, ops: &[Op], num_regs: usize) {
        self.writes.build::<true>(ops, num_regs);
    }

    fn rebuild(&mut self, ops: &[Op], num_regs: usize) {
        self.rebuild_writes(ops, num_regs);
        self.reads.build::<false>(ops, num_regs);
    }

    /// Op indices reading `r`, in program order.
    fn reads_of(&self, r: u16) -> &[u32] {
        self.reads.range(r)
    }

    /// Number of registers the index covers.
    fn len(&self) -> usize {
        self.reads.off.len() - 1
    }

    /// Op indices writing `r`, in program order.
    fn writes_of(&self, r: u16) -> &[u32] {
        self.writes.range(r)
    }

    /// True if any op outside `[lo, hi)` reads `r`.
    fn read_outside(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        first > 0 || list.last().is_some_and(|&j| (j as usize) >= hi)
    }

    /// True if any op in `[lo, hi)` reads `r`.
    fn read_within(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        list.get(first).is_some_and(|&j| (j as usize) < hi)
    }
}

#[inline(never)]
fn count_reads(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = Vec::new();
    fill_read_counts(ops, num_regs, &mut counts);
    counts
}

/// Fills `counts` with one read count per register.
#[inline(never)]
fn fill_read_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_reads_into(counts);
    }
}

#[inline(never)]
fn count_writes(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = vec![0u32; num_regs];
    for op in ops {
        op.bump_writes_into(&mut counts);
    }
    counts
}

/// Fills `counts` with one write count per register.
#[inline(never)]
fn fill_write_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_writes_into(counts);
    }
}

/// Straight-line block id per op: a new block starts at every jump target and after every
/// control op, so ops sharing an id always execute together.
fn block_ids(ops: &[Op]) -> Vec<u32> {
    let targets = collect_jump_targets(ops);
    let mut ids = Vec::with_capacity(ops.len());
    let mut id = 0u32;
    for (i, op) in ops.iter().enumerate() {
        if targets[i] {
            id += 1;
        }
        ids.push(id);
        if op.is_control() {
            id += 1;
        }
    }
    ids
}

/// Drops ops where `keep` is false and retargets jumps to the next kept op.
fn retain_ops(mut ops: Vec<Op>, keep: &[bool]) -> Vec<Op> {
    let len = ops.len();
    let mut out = 0usize;
    if ops.iter().any(|op| op.jump_target().is_some()) {
        let mut remap = vec![0u32; len + 1];
        for i in 0..len {
            remap[i] = out as u32;
            if keep[i] {
                let op = ops[i];
                ops[out] = op;
                out += 1;
            }
        }
        remap[len] = out as u32;
        ops.truncate(out);
        remap_targets(&mut ops, &remap);
        return ops;
    }
    for i in 0..len {
        if keep[i] {
            let op = ops[i];
            ops[out] = op;
            out += 1;
        }
    }
    ops.truncate(out);
    ops
}

/// Verifies every register index, jump target, and mask-stack depth in one pass.
#[inline(never)]
pub fn verify(shader: &CompiledShader) -> Result<(), String> {
    for (pc, op) in shader.setup_ops.iter().chain(&shader.ops).enumerate() {
        if let Op::LoadConst { idx, .. } = *op {
            if idx as usize >= shader.const_pool.len() {
                let len = shader.const_pool.len();
                return Err(format!("op {pc}: const_pool index {idx} >= {len}"));
            }
        }
    }
    verify_ops(&shader.setup_ops, shader.num_regs)?;
    verify_ops(&shader.ops, shader.num_regs)
}

fn verify_ops(ops: &[Op], num_regs: usize) -> Result<(), String> {
    let limit = ops.len() as u32;
    let mut depth = 0usize;
    for (pc, op) in ops.iter().enumerate() {
        if let Op::UniformSpan { len } = *op {
            let end = pc + 1 + usize::from(len);
            if end > ops.len() {
                return Err(format!("op {pc}: uniform span past end {}", ops.len()));
            }
            if ops[pc + 1..end].iter().any(|inner| {
                inner.jump_target().is_some()
                    || matches!(
                        inner,
                        Op::MaskPop | Op::ReturnVec4 { .. } | Op::Discard | Op::UniformSpan { .. }
                    )
                    || !span_op_eligible(inner)
            }) {
                return Err(format!("op {pc}: uniform span holds a non-uniform op"));
            }
        }
        if let Some(t) = op.jump_target() {
            if t > limit {
                return Err(format!("op {pc}: jump target {t} past end {limit}"));
            }
            // Only `Jump` and `LoopEnd` carry a backward back edge; every other target is a
            // forward skip, so an optimizer bug cannot emit an uncounted backward branch.
            if t <= pc as u32 && !matches!(op, Op::Jump { .. } | Op::LoopEnd { .. }) {
                return Err(format!("op {pc}: backward jump target {t}"));
            }
        }
        let read_end = op.max_read_end();
        if read_end > num_regs {
            return Err(format!(
                "op {pc}: read register {} >= {num_regs}",
                read_end - 1
            ));
        }
        let write_end = op.max_write_end();
        if write_end > num_regs {
            return Err(format!(
                "op {pc}: write register {} >= {num_regs}",
                write_end - 1
            ));
        }
        let mut range_bad = None;
        op.for_each_range(|base, len| {
            if base as usize + len > num_regs && range_bad.is_none() {
                range_bad = Some(format!(
                    "op {pc}: range {base}..{} >= {num_regs}",
                    base as usize + len
                ));
            }
        });
        if let Some(e) = range_bad {
            return Err(e);
        }
        match op {
            Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. } => {
                depth += 1;
                if depth >= MASK_STACK_DEPTH {
                    return Err(format!(
                        "op {pc}: mask stack deeper than {}",
                        MASK_STACK_DEPTH - 1
                    ));
                }
            }
            Op::MaskPop | Op::LoopEnd { .. } => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("op {pc}: mask stack underflow"))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// A register with no live copy alias.
const NO_ALIAS: u16 = u16::MAX;

/// One register's live copy alias and the versions that keep it current.
#[derive(Clone, Copy)]
struct AliasSlot {
    src: u16,
    src_ver: u32,
    epoch: u32,
}

impl AliasSlot {
    const EMPTY: Self = Self {
        src: NO_ALIAS,
        src_ver: 0,
        epoch: 0,
    };
}

/// Copy aliases for the current basic block, as flat per-register slots. Each slot records the
/// write version of its source and the block epoch, so a later write drops it in O(1) instead of
/// scanning every live alias. One table is reused by every `propagate_copies` call in a compile.
#[derive(Default)]
struct AliasTable {
    slots: Vec<AliasSlot>,
    current_epoch: u32,
    /// Write version per register, bumped by every write.
    ver: Vec<u32>,
    /// Slots written in the current epoch, so an empty table skips read rewriting.
    active: usize,
}

impl AliasTable {
    /// Starts a fresh table generation without walking the slots.
    fn reset(&mut self) {
        self.next_epoch();
    }

    /// Ends the current basic block without walking the table.
    fn clear(&mut self) {
        self.next_epoch();
    }

    fn next_epoch(&mut self) {
        if self.current_epoch == u32::MAX {
            self.slots.fill(AliasSlot::EMPTY);
            self.current_epoch = 1;
        } else {
            self.current_epoch += 1;
        }
        self.active = 0;
    }

    #[inline(always)]
    fn has_active(&self) -> bool {
        self.active != 0
    }

    /// The copy source of `r`, while the copy still describes the live value.
    #[inline]
    fn get(&self, r: u16) -> Option<u16> {
        let slot = *self.slots.get(r as usize)?;
        if slot.src == NO_ALIAS || slot.epoch != self.current_epoch {
            return None;
        }
        if slot.src_ver != self.ver.get(slot.src as usize).copied()? {
            return None;
        }
        Some(slot.src)
    }

    #[inline]
    fn insert(&mut self, dst: u16, src: u16) {
        let i = dst as usize;
        if self.slots.len() <= i {
            self.slots.resize(i + 1, AliasSlot::EMPTY);
        }
        let src_idx = src as usize;
        if self.ver.len() <= src_idx {
            self.ver.resize(src_idx + 1, 0);
        }
        let was_active = self.slots[i].epoch == self.current_epoch && self.slots[i].src != NO_ALIAS;
        if !was_active {
            self.active += 1;
        }
        self.slots[i] = AliasSlot {
            src,
            src_ver: self.ver[src_idx],
            epoch: self.current_epoch,
        };
    }

    /// Records a write of `r`, which ends any copy into or out of it.
    #[inline]
    fn write(&mut self, r: u16) {
        let i = r as usize;
        if self.ver.len() <= i {
            self.ver.resize(i + 1, 0);
        }
        self.ver[i] += 1;
        if let Some(slot) = self.slots.get_mut(i) {
            if slot.epoch == self.current_epoch && slot.src != NO_ALIAS {
                self.active -= 1;
            }
            slot.src = NO_ALIAS;
        }
    }
}

/// The contiguous base a `base..base + len` operand resolves to when every lane follows the copy
/// chain onto the next register, so a vector read can be rewritten as one contiguous range.
fn contiguous_alias(alias: &AliasTable, base: u16, len: usize) -> Option<u16> {
    let mut first = None;
    for k in 0..len {
        let r = base.checked_add(k as u16)?;
        let target = alias.get(r).unwrap_or(r);
        match first {
            None => first = Some(target),
            Some(base0) if target != base0.checked_add(k as u16)? => return None,
            Some(_) => {}
        }
    }
    first
}

/// Maps one scalar read register through `alias`, reporting whether it changed.
#[inline]
fn alias_scalar(alias: &AliasTable, r: &mut u16) -> bool {
    if let Some(src) = alias.get(*r) {
        *r = src;
        true
    } else {
        false
    }
}

/// Maps one contiguous read range through `alias`, refusing a result that starts inside the op's
/// own written range `write`.
#[inline]
fn alias_range(alias: &AliasTable, base: &mut u16, len: usize, write: Option<u16>) -> bool {
    let Some(mapped) = contiguous_alias(alias, *base, len) else {
        return false;
    };
    if mapped == *base {
        return false;
    }
    let disjoint = match write {
        Some(dst) => {
            u32::from(mapped) >= u32::from(dst) || u32::from(mapped) + len as u32 <= u32::from(dst)
        }
        None => true,
    };
    if disjoint {
        *base = mapped;
        true
    } else {
        false
    }
}

impl Op {
    /// Rewrites this op's scalar and contiguous-range reads through `alias`, matching the two
    /// visitor passes `propagate_copies` runs in sequence without dispatching twice.
    #[inline(never)]
    fn propagate_alias_reads(&mut self, alias: &AliasTable) -> bool {
        let mut changed = false;
        match self {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. }
            | Op::BitUn { src, .. }
            | Op::TextureSize2D { lod: src, .. }
            | Op::TextureSize3D { lod: src, .. }
            | Op::LoopPush { cond: src, .. }
            | Op::MaskPush { cond: src, .. }
            | Op::LoadUniformIndexed { idx: src, .. }
            | Op::LoadRegIndexed { idx: src, .. }
            | Op::ExitIf { cond: src, .. }
            | Op::MaskedClearIf { cond: src, .. } => {
                changed |= alias_scalar(alias, src);
            }
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. }
            | Op::ExitIfCmp { a, b, .. }
            | Op::Step { edge: a, x: b, .. }
            | Op::Sample2D { u: a, v: b, .. }
            | Op::StoreRegIndexed { idx: a, src: b, .. } => {
                changed |= alias_scalar(alias, a);
                changed |= alias_scalar(alias, b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::Select {
                cond: a,
                t: b,
                f: c,
                ..
            }
            | Op::Sample2DLod {
                u: a, v: b, lod: c, ..
            }
            | Op::SampleCube {
                x: a, y: b, z: c, ..
            }
            | Op::TexelFetch2D {
                x: a, y: b, lod: c, ..
            }
            | Op::Sample2DShadow {
                u: a,
                v: b,
                ref_z: c,
                ..
            }
            | Op::Sample2DArray {
                u: a,
                v: b,
                layer: c,
                ..
            }
            | Op::Sample3D {
                u: a, v: b, w: c, ..
            }
            | Op::BitfieldExtract {
                val: a,
                offset: b,
                bits: c,
                ..
            } => {
                changed |= alias_scalar(alias, a);
                changed |= alias_scalar(alias, b);
                changed |= alias_scalar(alias, c);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                changed |= alias_scalar(alias, base);
                changed |= alias_scalar(alias, insert);
                changed |= alias_scalar(alias, offset);
                changed |= alias_scalar(alias, bits);
            }
            Op::Dot3 { dst, a, b, .. } | Op::Cross3 { dst, a, b, .. } => {
                changed |= alias_range(alias, a, 3, Some(*dst));
                changed |= alias_range(alias, b, 3, Some(*dst));
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                count,
                score,
                ..
            } => {
                if *score != u16::MAX {
                    changed |= alias_scalar(alias, score);
                }
                let write = Some(*dst);
                changed |= alias_range(alias, dir, 3, write);
                changed |= alias_range(alias, base, 3 * usize::from(*count), write);
            }
            Op::ReduceDot3 {
                dst,
                dir,
                base,
                count,
                ..
            } => {
                let write = Some(*dst);
                changed |= alias_range(alias, dir, 3, write);
                changed |= alias_range(alias, base, 3 * usize::from(*count), write);
            }
            Op::Norm3 { dst, src } => {
                changed |= alias_range(alias, src, 3, Some(*dst));
            }
            Op::Reflect3 { dst, i, n } => {
                let write = Some(*dst);
                changed |= alias_range(alias, i, 3, write);
                changed |= alias_range(alias, n, 3, write);
            }
            Op::Smoothstep {
                dst,
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                for (r, bit) in [(&mut *x, 0b100u8), (&mut *e0, 0b1), (&mut *e1, 0b10)] {
                    if *flags & bit != 0 {
                        changed |= alias_scalar(alias, r);
                    }
                }
                for (base, bit) in [(&mut *x, 0b100u8), (&mut *e0, 0b1), (&mut *e1, 0b10)] {
                    let len = if *flags & bit != 0 { 1 } else { n };
                    changed |= alias_range(alias, base, len, write);
                }
            }
            Op::VecMov {
                count, dst, src, ..
            }
            | Op::VecMaskedMov {
                count, dst, src, ..
            }
            | Op::VecUn {
                count, dst, src, ..
            } => {
                changed |= alias_range(alias, src, usize::from(*count), Some(*dst));
            }
            Op::VecBinS {
                count, dst, a, s, ..
            } => {
                changed |= alias_scalar(alias, s);
                changed |= alias_range(alias, a, usize::from(*count), Some(*dst));
            }
            Op::VecBin {
                count, dst, a, b, ..
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
            }
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecMaskedFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
                ..
            } => {
                changed |= alias_scalar(alias, s);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, c, n, write);
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
                changed |= alias_range(alias, c, n, write);
            }
            Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f: fv,
                ..
            } => {
                changed |= alias_scalar(alias, cond);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, t, n, write);
                changed |= alias_range(alias, fv, n, write);
            }
            Op::VecMixS {
                count,
                dst,
                a,
                b,
                t,
                ..
            } => {
                changed |= alias_scalar(alias, t);
                let n = usize::from(*count);
                let write = Some(*dst);
                changed |= alias_range(alias, a, n, write);
                changed |= alias_range(alias, b, n, write);
            }
            Op::VecClampS {
                count,
                dst,
                src,
                lo,
                hi,
                ..
            } => {
                changed |= alias_scalar(alias, lo);
                changed |= alias_scalar(alias, hi);
                changed |= alias_range(alias, src, usize::from(*count), Some(*dst));
            }
            Op::VecStoreOutput { count, src, .. } => {
                changed |= alias_range(alias, src, usize::from(*count), None);
            }
            Op::ReturnVec4 { src } => {
                changed |= alias_range(alias, src, 4, None);
            }
            Op::SampleCubeLod { dir, lod, .. }
            | Op::Sample2DArrayLod { uvl: dir, lod, .. }
            | Op::Sample3DLod { uvw: dir, lod, .. }
            | Op::TexelFetch2DArray { xyl: dir, lod, .. }
            | Op::TexelFetch3D { xyz: dir, lod, .. } => {
                changed |= alias_scalar(alias, lod);
                changed |= alias_range(alias, dir, 3, None);
            }
            _ => {}
        }
        changed
    }
}

/// Replaces reads of `dst` with `src` for `Mov { dst, src }` within each basic block, tracking
/// aliases until either side is overwritten. Range reads follow the chain only while their lanes
/// stay contiguous and never resolve below the op's own destination range, and dead-op elimination
/// drops any copy whose `dst` becomes unread.
#[inline(never)]
fn propagate_copies(ops: &mut [Op], scratch: &mut Scratch) -> bool {
    // Only a `Mov`/`VecMov` can seed the alias table; without one no read is ever rewritten.
    let Scratch {
        alias,
        targets,
        control,
        ..
    } = scratch;
    let (has_targets, has_control, has_copy) = scan_targets_and_control(ops, targets, control);
    if !has_copy {
        return false;
    }
    alias.reset();
    let mut changed = false;

    for (i, op) in ops.iter_mut().enumerate() {
        if has_targets && targets[i] {
            alias.clear();
        }
        if alias.has_active() {
            changed |= op.propagate_alias_reads(&*alias);
        }
        if has_control && control[i] {
            alias.clear();
            continue;
        }
        let cur = *op;
        match cur {
            Op::Mov { dst, src } => {
                if alias.has_active() {
                    alias.write(dst);
                }
                if dst != src {
                    alias.insert(dst, src);
                }
            }
            Op::VecMov { count, dst, src } if !ranges_overlap(dst, src, u16::from(count)) => {
                if alias.has_active() {
                    for k in 0..u16::from(count) {
                        alias.write(dst.wrapping_add(k));
                    }
                }
                for k in 0..u16::from(count) {
                    let (d, s) = (dst.wrapping_add(k), src.wrapping_add(k));
                    if d != s {
                        alias.insert(d, s);
                    }
                }
            }
            _ => {
                if alias.has_active() {
                    macro_rules! one {
                        ($r:expr) => {
                            alias.write($r)
                        };
                    }
                    macro_rules! range {
                        ($b:expr, $n:expr) => {{
                            for k in 0..$n {
                                alias.write($b.wrapping_add(k as u16));
                            }
                        }};
                    }
                    op_writes!(&cur, one, range);
                }
            }
        }
    }
    changed
}

/// Flat must-analysis table: row `i` holds `words` bits for op `i`.
struct MustReach {
    words: usize,
    data: Vec<u64>,
}

impl MustReach {
    fn bit_set(&self, i: usize, bit: u32) -> bool {
        if self.words == 0 {
            return false;
        }
        let w = (bit / 64) as usize;
        self.data
            .get(i * self.words + w)
            .is_some_and(|word| word & (1u64 << (bit % 64)) != 0)
    }
}

/// Must-analysis over the control-flow graph of `ops`: bit `k` is set in `ins[i]` when every path
/// from the entry to op `i` has executed the op that raises bit `k` in `op_bits`, a list of
/// `(op index, bit)` pairs sorted by op index. The fallthrough edge is kept even for terminators,
/// which can only weaken the result.
fn must_reach(ops: &[Op], op_bits: &[(u32, u32)], bits: u32) -> MustReach {
    let nodes = ops.len() + 1;
    let words = (bits as usize).div_ceil(64);
    let mut off = vec![0u32; nodes + 1];
    for (i, op) in ops.iter().enumerate() {
        off[i + 2] += 1;
        if let Some(target) = op.jump_target() {
            off[(target as usize).min(ops.len()) + 1] += 1;
        }
    }
    for i in 0..nodes {
        off[i + 1] += off[i];
    }
    let mut preds = vec![0u32; off[nodes] as usize];
    let mut cursor = off[..nodes].to_vec();
    for (i, op) in ops.iter().enumerate() {
        let node = i + 1;
        preds[cursor[node] as usize] = i as u32;
        cursor[node] += 1;
        if let Some(target) = op.jump_target() {
            let t = (target as usize).min(ops.len());
            preds[cursor[t] as usize] = i as u32;
            cursor[t] += 1;
        }
    }
    let mut ins = vec![u64::MAX; nodes * words];
    ins[..words].fill(0);
    let mut outs = vec![0u64; ops.len() * words];
    let mut next = vec![u64::MAX; words];
    let mut out = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        let mut cursor_bits = 0usize;
        for i in 0..nodes {
            let row = i * words;
            if i > 0 {
                next.fill(u64::MAX);
                for &p in &preds[off[i] as usize..off[i + 1] as usize] {
                    let base = p as usize * words;
                    for (w, slot) in next.iter_mut().enumerate() {
                        *slot &= outs[base + w];
                    }
                }
                if next != ins[row..row + words] {
                    ins[row..row + words].copy_from_slice(&next);
                    changed = true;
                }
            }
            out.copy_from_slice(&ins[row..row + words]);
            while let Some(&(op, bit)) = op_bits.get(cursor_bits) {
                if op as usize != i {
                    break;
                }
                out[(bit / 64) as usize] |= 1u64 << (bit % 64);
                cursor_bits += 1;
            }
            if i < ops.len() {
                let orow = i * words;
                if out != outs[orow..orow + words] {
                    outs[orow..orow + words].copy_from_slice(&out);
                    changed = true;
                }
            }
        }
    }
    MustReach { words, data: ins }
}

/// Copy destinations `propagate_single_defs` may rewrite: the register's only write is an
/// unmasked `Mov`, it holds no initialised or ranged value, and its source is invariant, or
/// written once earlier by a full-lane write. A must-analysis over the real control-flow edges
/// then proves the copy reaches every read, so a path that skips it keeps its own register.
fn single_def_copies(shader: &CompiledShader) -> RegMap<u16> {
    let n = shader.num_regs;
    let ops = &shader.ops;
    if ops.is_empty() || !ops.iter().any(|op| matches!(op, Op::Mov { .. })) {
        return RegMap::default();
    }
    let writes_ops = count_writes(ops, n);
    let mut writes_total = writes_ops.clone();
    for op in &shader.setup_ops {
        op.bump_writes_into(&mut writes_total);
    }
    let mut initialised = vec![false; n];
    let inits = shader.const_inits.iter().map(|&(r, _)| r);
    for r in inits.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        if let Some(slot) = initialised.get_mut(r as usize) {
            *slot = true;
        }
    }
    let mut ranged = vec![false; n];
    for op in shader.setup_ops.iter().chain(ops) {
        op.for_each_range(|base, len| {
            for k in 0..len {
                if let Some(slot) = ranged.get_mut(base as usize + k) {
                    *slot = true;
                }
            }
        });
    }
    let mut def_at = vec![usize::MAX; n];
    let mut op_writes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        op_writes.clear();
        op.collect_writes(&mut op_writes);
        for &r in &op_writes {
            if let Some(slot) = def_at.get_mut(r as usize) {
                if *slot == usize::MAX {
                    *slot = i;
                }
            }
        }
    }

    // One analysis bit per copy and per distinct source definition, so a read must be preceded by
    // both the copy and, for a chained source, the write that gave it the copied value.
    let mut candidate: Vec<Option<u32>> = vec![None; n];
    let mut copies: Vec<(u16, u16, u32, Option<u32>)> = Vec::new();
    let mut op_bits: Vec<(u32, u32)> = Vec::new();
    let mut def_bits = vec![u32::MAX; ops.len()];
    let mut bits = 0u32;
    for (i, op) in ops.iter().enumerate() {
        let Op::Mov { dst, src } = *op else { continue };
        if dst == src || writes_total.get(dst as usize).copied() != Some(1) {
            continue;
        }
        if initialised.get(dst as usize).copied().unwrap_or(false)
            || ranged.get(dst as usize).copied().unwrap_or(false)
            || candidate.get(dst as usize).copied().flatten().is_some()
        {
            continue;
        }
        let source_bit = match writes_ops.get(src as usize).copied() {
            Some(0) => None,
            Some(1) => {
                let def = def_at.get(src as usize).copied().unwrap_or(usize::MAX);
                if def >= i || !ops.get(def).is_some_and(Op::writes_all_lanes) {
                    continue;
                }
                if def_bits[def] == u32::MAX {
                    op_bits.push((def as u32, bits));
                    def_bits[def] = bits;
                    bits += 1;
                }
                Some(def_bits[def])
            }
            _ => continue,
        };
        op_bits.push((i as u32, bits));
        candidate[dst as usize] = Some(bits);
        copies.push((dst, src, bits, source_bit));
        bits += 1;
    }
    if copies.is_empty() {
        return RegMap::default();
    }
    op_bits.sort_unstable_by_key(|&(op, _)| op);

    let ins = must_reach(ops, &op_bits, bits);

    let mut dominated = vec![true; bits as usize];
    let mut source_of: Vec<Option<u32>> = vec![None; bits as usize];
    for &(_, _, bit, source_bit) in &copies {
        source_of[bit as usize] = source_bit;
    }
    let mut reads = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let Some(bit) = candidate.get(r as usize).copied().flatten() else {
                continue;
            };
            let proven = ins.bit_set(i, bit)
                && source_of[bit as usize].is_none_or(|source| ins.bit_set(i, source));
            if !proven {
                dominated[bit as usize] = false;
            }
        }
    }
    let mut replace = RegMap::new(n);
    for &(dst, src, bit, _) in &copies {
        if dominated[bit as usize] {
            replace.insert(dst, src);
        }
    }
    replace
}

/// Rewrites every read of a provably single-definition copy's destination to its source, so a
/// `Mov` that survives per-block propagation across a merge point disappears.
#[inline(never)]
fn propagate_single_defs(shader: &mut CompiledShader) -> bool {
    let mut replace = single_def_copies(shader);
    if replace.is_empty() {
        return false;
    }
    for key in 0..replace.slots.len() {
        let Some(mut to) = replace.get(key as u16) else {
            continue;
        };
        for _ in 0..64 {
            match replace.get(to) {
                Some(next) if next != to => to = next,
                _ => break,
            }
        }
        replace.insert(key as u16, to);
    }
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&replace));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    map.changed
}

/// Drops `const_inits`/`uniform_inits` entries no op reads. The read set also includes the whole
/// base range of `LoadRegIndexed`/`StoreRegIndexed`, so indexed arrays stay live, and the uniform
/// reflection is untouched: only the per-draw register copy shrinks.
#[inline(never)]
fn prune_dead_inits(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.const_inits.is_empty() && shader.uniform_inits.is_empty() {
        return;
    }
    let n = shader.num_regs;
    let live = &mut scratch.ok;
    live.clear();
    live.resize(n, false);
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        mark_reads(op, &mut live[..], true);
    }
    let keep = |r: u16| live.get(r as usize).copied().unwrap_or(true);
    shader.const_inits.retain(|&(r, _)| keep(r));
    shader.uniform_inits.retain(|&(r, _)| keep(r));
}

/// Marks `slot` in `set` when it exists.
fn set_flag(set: &mut [bool], r: u16, value: bool) {
    if let Some(slot) = set.get_mut(r as usize) {
        *slot = value;
    }
}

/// Marks every register `op` reads in `flags`.
#[inline]
fn mark_reads(op: &Op, flags: &mut [bool], value: bool) {
    op.mark_reads_into(flags, value);
}

/// Marks every register `op` writes in `flags`.
#[inline]
fn mark_writes(op: &Op, flags: &mut [bool], value: bool) {
    op.mark_writes_into(flags, value);
}

/// At most four registers per tracked op: scalar ops write one and vector ops 2..=4.
const MAX_TRACKED_WRITES: usize = 4;

fn push_result(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    bits: u32,
) {
    match out.get_mut(*len) {
        Some(slot) => {
            *slot = (dst, bits);
            *len += 1;
        }
        None => *valid = false,
    }
}

fn push_unary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    x: Option<u32>,
    f: impl Fn(f32) -> f32,
) {
    match x {
        Some(x) => push_result(out, len, valid, dst, f(f32::from_bits(x)).to_bits()),
        None => *valid = false,
    }
}

fn push_binary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    a: Option<u32>,
    b: Option<u32>,
    f: impl Fn(f32, f32) -> f32,
) {
    match (a, b) {
        (Some(a), Some(b)) => {
            push_result(
                out,
                len,
                valid,
                dst,
                f(f32::from_bits(a), f32::from_bits(b)).to_bits(),
            );
        }
        _ => *valid = false,
    }
}

fn push_ternary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    a: Option<u32>,
    b: Option<u32>,
    c: Option<u32>,
    f: impl Fn(f32, f32, f32) -> f32,
) {
    match (a, b, c) {
        (Some(a), Some(b), Some(c)) => {
            let v = f(f32::from_bits(a), f32::from_bits(b), f32::from_bits(c));
            push_result(out, len, valid, dst, v.to_bits());
        }
        _ => *valid = false,
    }
}

fn bin_const(a: f32, b: f32, op: VecBinOp) -> Option<f32> {
    match op {
        VecBinOp::Add => Some(a + b),
        VecBinOp::Sub => Some(a - b),
        VecBinOp::Mul => Some(a * b),
        VecBinOp::Div => Some(a / b),
        VecBinOp::Min | VecBinOp::Max => None,
        // `a` is the edge and `b` the x operand of `step(edge, x)`; NaN compares false.
        VecBinOp::Step => Some(if b >= a { 1.0 } else { 0.0 }),
        VecBinOp::StepR => Some(if a >= b { 1.0 } else { 0.0 }),
        // `a` is the lane operand and `b` the shared scalar: `splat - x` and `splat / x`.
        VecBinOp::SubR => Some(b - a),
        VecBinOp::DivR => Some(b / a),
    }
}

fn un_const(a: f32, op: VecUnOp) -> Option<f32> {
    match op {
        VecUnOp::Neg => Some(-a),
        VecUnOp::Abs => Some(a.abs()),
        VecUnOp::Sqrt => Some(a.sqrt()),
        VecUnOp::Floor => Some(a.floor()),
        VecUnOp::Fract => Some(a - a.floor()),
        VecUnOp::Exp => Some(a.exp()),
        VecUnOp::Exp2 => Some(a.exp2()),
        VecUnOp::Sin => Some(a.sin()),
        VecUnOp::Cos => Some(a.cos()),
    }
}

/// True when a lane-ascending run may read `src..src + n` while writing `dst..dst + n` in place.
fn ranges_ok(dst: u16, src: u16, n: u16) -> bool {
    let (d, s, n) = (u32::from(dst), u32::from(src), u32::from(n));
    s >= d || s + n <= d
}

/// Evaluates one pure scalar or vector op over known constant bits, updating `known` in place.
/// Unsupported ops or unknown inputs leave every written register unknown.
#[inline(never)]
fn track_constant_op(op: Op, known: &mut RegMap<u32>) {
    if !op.writes_any() {
        return;
    }
    let mut results = [(0u16, 0u32); MAX_TRACKED_WRITES];
    let mut n = 0usize;
    let mut valid = true;
    match op {
        Op::Mov { dst, src } => match known.get(src) {
            Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
            None => valid = false,
        },
        Op::Neg { dst, src } => {
            push_unary(&mut results, &mut n, &mut valid, dst, known.get(src), |x| {
                -x
            });
        }
        Op::Abs { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::abs,
            );
        }
        Op::Floor { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::floor,
            );
        }
        Op::Fract { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                |x: f32| x - x.floor(),
            );
        }
        Op::Sqrt { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::sqrt,
            );
        }
        Op::Trunc { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::trunc,
            );
        }
        Op::Ceil { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::ceil,
            );
        }
        Op::Round { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::round_ties_even,
            );
        }
        Op::Add { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x + y,
            );
        }
        Op::Sub { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x - y,
            );
        }
        Op::Mul { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x * y,
            );
        }
        Op::Div { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x / y,
            );
        }
        Op::MulAdd { dst, a, b, c } => push_ternary(
            &mut results,
            &mut n,
            &mut valid,
            dst,
            known.get(a),
            known.get(b),
            known.get(c),
            |a, b, c| a * b + c,
        ),
        Op::Select { dst, cond, t, f } => match known.get(cond) {
            Some(0) => match known.get(f) {
                Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
                None => valid = false,
            },
            Some(u32::MAX) => match known.get(t) {
                Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
                None => valid = false,
            },
            _ => valid = false,
        },
        Op::VecMov { count, dst, src } => {
            if !ranges_ok(dst, src, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    match known.get(src.wrapping_add(k)) {
                        Some(v) => {
                            push_result(&mut results, &mut n, &mut valid, dst.wrapping_add(k), v)
                        }
                        None => valid = false,
                    }
                }
            }
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => {
            if !ranges_ok(dst, a, u16::from(count)) || !ranges_ok(dst, b, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    let x = known.get(a.wrapping_add(k));
                    let y = known.get(b.wrapping_add(k));
                    match (x, y) {
                        (Some(x), Some(y)) => {
                            match bin_const(f32::from_bits(x), f32::from_bits(y), op) {
                                Some(v) => {
                                    push_result(
                                        &mut results,
                                        &mut n,
                                        &mut valid,
                                        dst.wrapping_add(k),
                                        v.to_bits(),
                                    );
                                }
                                None => valid = false,
                            }
                        }
                        _ => valid = false,
                    }
                }
            }
        }
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => {
            if !ranges_ok(dst, a, u16::from(count)) {
                valid = false;
            } else {
                let scalar = known.get(s);
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    let x = known.get(a.wrapping_add(k));
                    match (x, scalar) {
                        (Some(x), Some(y)) => {
                            match bin_const(f32::from_bits(x), f32::from_bits(y), op) {
                                Some(v) => {
                                    push_result(
                                        &mut results,
                                        &mut n,
                                        &mut valid,
                                        dst.wrapping_add(k),
                                        v.to_bits(),
                                    );
                                }
                                None => valid = false,
                            }
                        }
                        _ => valid = false,
                    }
                }
            }
        }
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => {
            if !ranges_ok(dst, src, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    match known.get(src.wrapping_add(k)) {
                        Some(bits) => match un_const(f32::from_bits(bits), op) {
                            Some(v) => {
                                push_result(
                                    &mut results,
                                    &mut n,
                                    &mut valid,
                                    dst.wrapping_add(k),
                                    v.to_bits(),
                                );
                            }
                            None => valid = false,
                        },
                        None => valid = false,
                    }
                }
            }
        }
        _ => valid = false,
    }
    op.for_each_write(|r| known.remove(r));
    if valid {
        for &(r, v) in results.iter().take(n) {
            known.set_in_range(r, v);
        }
    }
}

/// The bit value every register holds at draw time, from `const_inits` and `setup_ops`.
#[inline(never)]
fn dense_reg_values(shader: &CompiledShader, written_in_ops: &[bool]) -> RegMap<u32> {
    let mut known = RegMap::new(shader.num_regs);
    fill_dense_reg_values(shader, written_in_ops, &mut known);
    known
}

/// Fills `known` with the draw-time bit value of every register, reusing the table's allocation.
fn fill_dense_reg_values(
    shader: &CompiledShader,
    written_in_ops: &[bool],
    known: &mut RegMap<u32>,
) {
    known.reset(shader.num_regs);
    for &(r, v) in &shader.const_inits {
        if !written_in_ops.get(r as usize).copied().unwrap_or(true) {
            known.insert(r, v.to_bits());
        }
    }
    for op in &shader.setup_ops {
        track_constant_op(*op, known);
    }
}

/// Compatibility wrapper for `reduction.rs`, whose signatures take std `HashMap`.
#[inline(never)]
fn constant_reg_values(shader: &CompiledShader, written_in_ops: &[bool]) -> HashMap<u16, u32> {
    dense_reg_values(shader, written_in_ops).iter().collect()
}

#[inline(never)]
fn fold_setup_value(op: Op, known: &RegMap<u32>) -> Option<(u16, u32)> {
    let v = |r| {
        known
            .get(r)
            .map(|bits| Lane4::splat_f32(f32::from_bits(bits)))
    };
    let (dst, result) = match op {
        Op::Mov { dst, src } => (dst, v(src)?),
        Op::Neg { dst, src } => (dst, v(src)?.neg()),
        Op::Abs { dst, src } => (dst, v(src)?.abs()),
        Op::Floor { dst, src } => (dst, v(src)?.floor()),
        Op::Fract { dst, src } => (dst, v(src)?.fract()),
        Op::Sqrt { dst, src } => (dst, v(src)?.sqrt()),
        Op::Rsqrt { dst, src } => (dst, v(src)?.rsqrt()),
        Op::Sin { dst, src } => (dst, v(src)?.sin()),
        Op::Cos { dst, src } => (dst, v(src)?.cos()),
        Op::Exp2 { dst, src } => (dst, v(src)?.exp2()),
        Op::Log2 { dst, src } => (dst, v(src)?.log2()),
        Op::Add { dst, a, b } => (dst, v(a)?.add(v(b)?)),
        Op::Sub { dst, a, b } => (dst, v(a)?.sub(v(b)?)),
        Op::Mul { dst, a, b } => (dst, v(a)?.mul(v(b)?)),
        Op::Div { dst, a, b } => (dst, v(a)?.div(v(b)?)),
        Op::MulAdd { dst, a, b, c } => (dst, v(a)?.mul(v(b)?).add(v(c)?)),
        Op::Min { dst, a, b } => (dst, v(a)?.min(v(b)?)),
        Op::Max { dst, a, b } => (dst, v(a)?.max(v(b)?)),
        Op::Clamp { dst, x, lo, hi } => (dst, v(x)?.max(v(lo)?).min(v(hi)?)),
        Op::Lt { dst, a, b } => (dst, v(a)?.lt(v(b)?)),
        Op::Le { dst, a, b } => (dst, v(a)?.le(v(b)?)),
        Op::Gt { dst, a, b } => (dst, v(a)?.gt(v(b)?)),
        Op::Ge { dst, a, b } => (dst, v(a)?.ge(v(b)?)),
        Op::Eq { dst, a, b } => (dst, v(a)?.eq(v(b)?)),
        Op::Ne { dst, a, b } => (dst, v(a)?.ne(v(b)?)),
        Op::And { dst, a, b } => (dst, v(a)?.and(v(b)?)),
        Op::Or { dst, a, b } => (dst, v(a)?.or(v(b)?)),
        Op::Not { dst, src } => (dst, v(src)?.not()),
        Op::Select { dst, cond, t, f } => (dst, Lane4::select(v(cond)?, v(t)?, v(f)?)),
        Op::Pow { dst, a, b } => (dst, v(a)?.pow(v(b)?)),
        Op::Atan2 { dst, y, x } => (dst, v(y)?.atan2(v(x)?)),
        _ => return None,
    };
    Some((dst, result.to_bits()[0]))
}

#[inline(never)]
fn optimize_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.setup_ops.iter().any(|op| op.is_control()) {
        return;
    }
    if shader.setup_ops.is_empty() {
        prune_dead_inits(shader, scratch);
        return;
    }
    let n = shader.num_regs;
    let mut setup_writes = vec![0usize; n];
    let mut body_writes = vec![false; n];
    let mut initialised = vec![false; n];
    let mut init_counts = vec![0usize; n];
    let mut ranged = vec![false; n];
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        set_flag(&mut initialised, r, true);
        init_counts[r as usize] += 1;
    }
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            setup_writes[r as usize] += 1;
        }
    }
    for op in &shader.ops {
        mark_writes(op, &mut body_writes, true);
    }
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        op.for_each_range(|base, len| {
            for i in 0..len {
                set_flag(&mut ranged, base.wrapping_add(i as u16), true);
            }
        });
    }
    let mut known = RegMap::new(n);
    let mut canonical: FxHashMap<u32, u16> = FxHashMap::default();
    for &(r, value) in &shader.const_inits {
        let i = r as usize;
        if setup_writes[i] == 0 && !body_writes[i] && init_counts[i] == 1 {
            known.insert(r, value.to_bits());
            canonical.entry(value.to_bits()).or_insert(r);
        }
    }
    let mut seen = vec![false; n];
    let mut aliases = RegMap::new(n);
    let mut kept = Vec::with_capacity(shader.setup_ops.len());
    for mut op in std::mem::take(&mut shader.setup_ops) {
        mark_reads(&op, &mut seen, true);
        {
            let mut map = ScalarReadState::new(ScalarReadMap::Regs(&aliases));
            op.for_each_scalar_read_mut(&mut map);
        }
        if let Some((dst, bits)) = fold_setup_value(op, &known) {
            let i = dst as usize;
            if setup_writes[i] == 1 && !body_writes[i] && !initialised[i] && !ranged[i] && !seen[i]
            {
                let target = *canonical.entry(bits).or_insert_with(|| {
                    shader.const_inits.push((dst, f32::from_bits(bits)));
                    known.insert(dst, bits);
                    dst
                });
                aliases.insert(dst, target);
                continue;
            }
        }
        kept.push(op);
    }
    shader.setup_ops = kept;
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&aliases));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    for _ in 0..4 {
        let mut changed = propagate_copies(&mut shader.setup_ops, scratch);
        changed |= dedupe_setup_ops(shader, scratch);
        changed |= eliminate_dead_setup_ops(shader, scratch);
        if !changed {
            break;
        }
    }
    prune_dead_inits(shader, scratch);
}

/// CSEs pure `setup_ops` and drops copies whose destination is not part of a register range.
#[inline(never)]
fn dedupe_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) -> bool {
    if shader.setup_ops.is_empty() || shader.setup_ops.iter().any(|op| op.jump_target().is_some()) {
        return false;
    }
    let n = shader.num_regs;
    let mut changed = eliminate_common_subexprs(&mut shader.setup_ops, n, scratch);
    if !shader
        .setup_ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. }))
    {
        return changed;
    }
    let mut ranged = vec![false; n];
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        op.for_each_range(|base, len| {
            for k in 0..len {
                set_flag(&mut ranged, base.wrapping_add(k as u16), true);
            }
        });
    }
    let mut initialised = vec![false; n];
    let inits = shader.const_inits.iter().map(|&(r, _)| r);
    for r in inits.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut initialised, r, true);
    }
    let mut setup_writes = vec![0u32; n];
    let mut last_setup_write: Vec<Option<usize>> = vec![None; n];
    let mut writes = Vec::new();
    for (i, op) in shader.setup_ops.iter().enumerate() {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if let Some(slot) = setup_writes.get_mut(r as usize) {
                *slot += 1;
            }
            if let Some(slot) = last_setup_write.get_mut(r as usize) {
                *slot = Some(i);
            }
        }
    }
    let mut op_writes = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut op_writes, true);
    }
    let mut setup_reads = vec![0u32; n];
    for op in &shader.setup_ops {
        op.bump_reads_into(&mut setup_reads);
    }
    let mut alias = RegMap::new(n);
    for (i, op) in shader.setup_ops.iter().enumerate() {
        if let Op::Mov { dst, src } = *op {
            let d = dst as usize;
            // The copied source must keep its setup value for the whole draw.
            let src_stable = !op_writes.get(src as usize).copied().unwrap_or(true)
                && match last_setup_write.get(src as usize).copied() {
                    Some(Some(last)) => last < i,
                    Some(None) => true,
                    None => false,
                };
            // A copy read by another setup op stays; only draw-level reads may be rewritten.
            let reusable = src_stable
                && setup_reads.get(d).copied() == Some(0)
                && !ranged.get(d).copied().unwrap_or(true)
                && !initialised.get(d).copied().unwrap_or(true)
                && setup_writes.get(d).copied() == Some(1)
                && !op_writes.get(d).copied().unwrap_or(true);
            if dst != src && reusable {
                alias.insert(dst, src);
            }
        }
    }
    if alias.is_empty() {
        return changed;
    }
    for key in 0..alias.slots.len() {
        let Some(mut to) = alias.get(key as u16) else {
            continue;
        };
        for _ in 0..64 {
            match alias.get(to) {
                Some(next) if next != to => to = next,
                _ => break,
            }
        }
        alias.insert(key as u16, to);
    }
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&alias));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    shader
        .setup_ops
        .retain(|op| !matches!(op, Op::Mov { dst, src } if alias.get(*dst) == Some(*src)));
    changed = true;
    changed
}

/// Packed constant-tuple key: `(len, low words, high words)` keeps the key in integer registers
/// across hash-map calls instead of spilling a `[u32; 4]` array through XMM.
type ConstTuple = (usize, u64, u64);

#[inline]
fn tuple_word(key: &ConstTuple, k: usize) -> u32 {
    match k {
        0 => key.1 as u32,
        1 => (key.1 >> 32) as u32,
        2 => key.2 as u32,
        _ => (key.2 >> 32) as u32,
    }
}

/// True when `key`'s `len` words match the `len`-word slice of `placed` starting at `off`.
#[inline]
fn tuple_subrange_eq(placed: &ConstTuple, off: usize, len: usize, key: &ConstTuple) -> bool {
    match (off, len) {
        (0, 2) => placed.1 == key.1,
        (0, 3) => placed.1 == key.1 && (placed.2 as u32) == (key.2 as u32),
        (0, 4) => placed.1 == key.1 && placed.2 == key.2,
        (1, 2) => ((placed.1 >> 32) | (placed.2 << 32)) == key.1,
        (1, 3) => ((placed.1 >> 32) | (placed.2 << 32)) == key.1 && (placed.2 >> 32) == key.2,
        (2, 2) => placed.2 == key.1,
        _ => false,
    }
}

/// Points every read-only constant register tuple at one canonical base, adding contiguous
/// `const_inits` when the tuple only exists as separate registers, so repeated copies vanish.
#[inline(never)]
fn canonicalize_constant_tuples(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.ops.is_empty() {
        return;
    }
    let n = shader.num_regs;
    let Scratch {
        written: written_in_ops,
        leader: written_in_setup,
        ok: range_used,
        immutable: known,
        const_preferred: preferred,
        const_seen: seen_keys,
        const_protected: protected,
        const_canonical: canonical,
        const_scalar_preferred: scalar_preferred,
        const_scalar_canonical: scalar_canonical,
        const_keys: keys,
        const_placed: placed,
        const_created: created,
        ..
    } = scratch;
    written_in_ops.clear();
    written_in_ops.resize(n, false);
    for op in &shader.ops {
        mark_writes(op, &mut written_in_ops[..], true);
    }
    fill_dense_reg_values(shader, &written_in_ops[..], known);
    if known.is_empty() {
        return;
    }
    written_in_setup.clear();
    written_in_setup.resize(n, false);
    for op in &shader.setup_ops {
        mark_writes(op, &mut written_in_setup[..], true);
    }
    let key_of = |base: u16, len: usize| -> Option<ConstTuple> {
        if !(2..=4).contains(&len) {
            return None;
        }
        let read = |k: u16| -> Option<u32> {
            let r = base.wrapping_add(k);
            if written_in_ops.get(r as usize).copied().unwrap_or(true) {
                None
            } else {
                known.get(r)
            }
        };
        let w0 = read(0)?;
        let w1 = read(1)?;
        let lo = u64::from(w0) | (u64::from(w1) << 32);
        if len == 2 {
            return Some((2, lo, 0));
        }
        let w2 = read(2)?;
        if len == 3 {
            return Some((3, lo, u64::from(w2)));
        }
        let w3 = read(3)?;
        Some((4, lo, u64::from(w2) | (u64::from(w3) << 32)))
    };
    keys.clear();
    seen_keys.clear();
    protected.clear();
    for op in &shader.ops {
        if let Op::Dot3 { a, b, .. } = *op {
            for base in [a, b] {
                if let Some(k) = key_of(base, 3) {
                    protected.insert(k);
                }
            }
        }
        let mut op = *op;
        op.for_each_read_range_mut(|base, len| {
            if let Some(k) = key_of(*base, len) {
                if seen_keys.insert(k) {
                    keys.push(k);
                }
            }
        });
    }
    preferred.clear();
    if !keys.is_empty() {
        for start in 0..n {
            let load = |r: usize| -> Option<u32> {
                if r >= n || written_in_setup[r] || written_in_ops[r] {
                    None
                } else {
                    known.get(r as u16)
                }
            };
            let Some(w0) = load(start) else { continue };
            let Some(w1) = start.checked_add(1).and_then(load) else {
                continue;
            };
            let lo = u64::from(w0) | (u64::from(w1) << 32);
            preferred.entry((2, lo, 0)).or_insert(start as u16);
            let Some(w2) = start.checked_add(2).and_then(load) else {
                continue;
            };
            preferred
                .entry((3, lo, u64::from(w2)))
                .or_insert(start as u16);
            let Some(w3) = start.checked_add(3).and_then(load) else {
                continue;
            };
            let hi = u64::from(w2) | (u64::from(w3) << 32);
            preferred.entry((4, lo, hi)).or_insert(start as u16);
        }
    }
    canonical.clear();
    canonical.reserve(keys.len());
    placed.clear();
    placed.reserve(keys.len());
    let mut fresh = n;
    created.clear();
    created.reserve(keys.len().saturating_mul(4));
    for key in keys.iter() {
        let len = key.0;
        let base = match preferred.get(key) {
            Some(&base) => base,
            None => {
                let fits = fresh
                    .checked_add(len)
                    .is_some_and(|end| end <= u16::MAX as usize + 1);
                if !fits {
                    continue;
                }
                let base = fresh as u16;
                for k in 0..len {
                    created.push((
                        base.wrapping_add(k as u16),
                        f32::from_bits(tuple_word(key, k)),
                    ));
                }
                fresh += len;
                base
            }
        };
        canonical.insert(*key, base);
        if !placed.iter().any(|&(pb, pkey)| pb == base && pkey == *key) {
            placed.push((base, *key));
        }
    }
    // Shorter non-`Dot3` tuples may reuse a subrange of a longer packed constant block.
    for key in keys.iter() {
        if protected.contains(key) {
            continue;
        }
        let len = key.0;
        let mut best: Option<(usize, u16)> = None;
        for &(pbase, pkey) in placed.iter() {
            let plen = pkey.0;
            if plen <= len {
                continue;
            }
            for off in 0..=plen - len {
                if tuple_subrange_eq(&pkey, off, len, key) {
                    let target = pbase + off as u16;
                    if best
                        .is_none_or(|(blen, bbase)| plen > blen || (plen == blen && target < bbase))
                    {
                        best = Some((plen, target));
                    }
                }
            }
        }
        if let Some((_, target)) = best {
            canonical.insert(*key, target);
        }
    }
    for op in &mut shader.ops {
        op.for_each_read_range_mut(|base, len| {
            if let Some(key) = key_of(*base, len) {
                if let Some(&target) = canonical.get(&key) {
                    if target != *base {
                        *base = target;
                    }
                }
            }
        });
    }
    range_used.clear();
    range_used.resize(n.max(fresh), false);
    for op in &mut shader.ops {
        op.for_each_read_range_mut(|base, len| {
            for k in 0..len {
                set_flag(&mut range_used[..], base.wrapping_add(k as u16), true);
            }
        });
    }
    for op in &mut shader.setup_ops {
        op.for_each_read_range_mut(|base, len| {
            for k in 0..len {
                set_flag(&mut range_used[..], base.wrapping_add(k as u16), true);
            }
        });
    }
    scalar_preferred.clear();
    for r in 0..n.max(fresh) {
        if written_in_setup.get(r).copied().unwrap_or(false)
            || written_in_ops.get(r).copied().unwrap_or(false)
            || !range_used.get(r).copied().unwrap_or(false)
        {
            continue;
        }
        if let Some(v) = known.get(r as u16) {
            scalar_preferred.entry(v).or_insert(r as u16);
        }
    }
    for &(r, v) in &created[..] {
        if range_used.get(r as usize).copied().unwrap_or(false) {
            scalar_preferred.entry(v.to_bits()).or_insert(r);
        }
    }
    for r in 0..n {
        if written_in_setup[r] || written_in_ops[r] || range_used.get(r).copied().unwrap_or(false) {
            continue;
        }
        if let Some(v) = known.get(r as u16) {
            scalar_preferred.entry(v).or_insert(r as u16);
        }
    }
    scalar_canonical.clear();
    let mut canonical_scalar = |source: u16| -> Option<u16> {
        let bits = known.get(source)?;
        let target = match scalar_canonical.get(&bits) {
            Some(&target) => target,
            None => {
                let target = match scalar_preferred.get(&bits) {
                    Some(&target) => target,
                    None => {
                        let fits = fresh
                            .checked_add(1)
                            .is_some_and(|end| end <= u16::MAX as usize + 1);
                        if !fits {
                            return None;
                        }
                        let target = fresh as u16;
                        created.push((target, f32::from_bits(bits)));
                        fresh += 1;
                        target
                    }
                };
                scalar_canonical.insert(bits, target);
                target
            }
        };
        Some(target)
    };
    {
        let mut visit = |r: &mut u16| {
            let source = *r;
            if written_in_ops.get(source as usize).copied().unwrap_or(true) {
                return;
            }
            if let Some(target) = canonical_scalar(source) {
                if target != source {
                    *r = target;
                }
            }
        };
        let mut state = ScalarReadState::new(ScalarReadMap::Custom(&mut visit));
        for op in &mut shader.ops {
            op.for_each_scalar_read_mut(&mut state);
        }
    }
    {
        let mut visit = |r: &mut u16| {
            let source = *r;
            if written_in_ops.get(source as usize).copied().unwrap_or(true)
                || written_in_setup
                    .get(source as usize)
                    .copied()
                    .unwrap_or(true)
            {
                return;
            }
            if let Some(target) = canonical_scalar(source) {
                if target != source {
                    *r = target;
                }
            }
        };
        let mut state = ScalarReadState::new(ScalarReadMap::Custom(&mut visit));
        for op in &mut shader.setup_ops {
            op.for_each_scalar_read_mut(&mut state);
        }
    }
    if !created.is_empty() {
        shader.const_inits.extend_from_slice(&created[..]);
        created.clear();
        shader.num_regs = shader.num_regs.max(fresh);
    }
}

/// The contiguous base holding `bits` as one tuple, appending fresh `const_inits` above `fresh`.
fn pack_constant_tuple<S: BuildHasher>(
    bits: &[u32; 4],
    len: usize,
    fresh: &mut usize,
    created: &mut Vec<(u16, f32)>,
    packed: &mut HashMap<(usize, [u32; 4]), u16, S>,
) -> Option<u16> {
    let key = (len, *bits);
    if let Some(&base) = packed.get(&key) {
        return Some(base);
    }
    let end = fresh.checked_add(len)?;
    if end > u16::MAX as usize + 1 {
        return None;
    }
    let base = *fresh as u16;
    for (k, &value) in bits.iter().enumerate().take(len) {
        created.push((base.wrapping_add(k as u16), f32::from_bits(value)));
    }
    *fresh = end;
    packed.insert(key, base);
    Some(base)
}

/// Packs both arms of a run of `len` `Select`s starting at `start`, returning their bases. An arm
/// that already reads consecutive registers is kept as is.
fn pack_select_arms(
    ops: &[Op],
    start: usize,
    len: usize,
    known: &RegMap<u32>,
    fresh: &mut usize,
    created: &mut Vec<(u16, f32)>,
    packed: &mut FxHashMap<(usize, [u32; 4]), u16>,
) -> Option<(u16, u16)> {
    let mut arms = [0u16; 2];
    for (side, arm) in arms.iter_mut().enumerate() {
        let mut lanes = [0u16; 4];
        for (k, lane) in lanes.iter_mut().enumerate().take(len) {
            let Op::Select { t, f, .. } = *ops.get(start + k)? else {
                return None;
            };
            *lane = if side == 0 { t } else { f };
        }
        if (0..len).all(|k| lanes[0].checked_add(k as u16) == Some(lanes[k])) {
            *arm = lanes[0];
            continue;
        }
        let mut bits = [0u32; 4];
        for (k, lane) in lanes.iter().enumerate().take(len) {
            bits[k] = known.get(*lane)?;
        }
        *arm = pack_constant_tuple(&bits, len, fresh, created, packed)?;
    }
    Some((arms[0], arms[1]))
}

/// Packs the constant `t` and `f` arms of adjacent `Select`s into contiguous canonical registers,
/// so `vectorize_runs` can coalesce them into one `VecSelect`. The longest packable prefix is
/// taken, so a later select with an unpackable arm does not block the rest.
#[inline(never)]
fn pack_select_tuples(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 || !shader.ops.iter().any(|op| matches!(op, Op::Select { .. })) {
        return;
    }
    let n = shader.num_regs;
    let mut written_in_ops = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut written_in_ops, true);
    }
    let known = dense_reg_values(shader, &written_in_ops);
    if known.is_empty() {
        return;
    }
    let targets = collect_jump_targets(&shader.ops);
    let mut fresh = n;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut packed: FxHashMap<(usize, [u32; 4]), u16> = FxHashMap::default();
    let mut rewrites: Vec<(usize, usize, u16, u16)> = Vec::new();
    let mut i = 0;
    while i < shader.ops.len() {
        let Some(Op::Select { dst, cond, .. }) = shader.ops.get(i).copied() else {
            i += 1;
            continue;
        };
        let mut max_len = 1usize;
        while max_len < 4 && !targets[i + max_len] {
            match shader.ops.get(i + max_len).copied() {
                Some(Op::Select {
                    dst: d, cond: c, ..
                }) if c == cond && d == dst.wrapping_add(max_len as u16) => max_len += 1,
                _ => break,
            }
        }
        // A longer run can end on a select whose arms do not pack, so try the longest packable
        // prefix: the data lanes still fuse when a scalar merge follows them.
        let chosen = (2..=max_len).rev().find_map(|len| {
            let in_dst =
                u32::from(cond) >= u32::from(dst) && u32::from(cond) < u32::from(dst) + len as u32;
            if in_dst {
                return None;
            }
            let (t, f) = pack_select_arms(
                &shader.ops,
                i,
                len,
                &known,
                &mut fresh,
                &mut created,
                &mut packed,
            )?;
            Some((len, t, f))
        });
        match chosen {
            Some((len, t, f)) => {
                rewrites.push((i, len, t, f));
                i += len;
            }
            None => i += 1,
        }
    }
    for (index, len, t, f) in rewrites {
        for k in 0..len {
            if let Op::Select {
                t: slot, f: fslot, ..
            } = &mut shader.ops[index + k]
            {
                *slot = t.wrapping_add(k as u16);
                *fslot = f.wrapping_add(k as u16);
            }
        }
    }
    if !created.is_empty() {
        shader.const_inits.extend(created);
        shader.num_regs = shader.num_regs.max(fresh);
    }
}

/// Drops pure `setup_ops` whose every written register is unread by the draw-level ops.
#[inline(never)]
fn eliminate_dead_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) -> bool {
    if shader.setup_ops.is_empty() || shader.setup_ops.iter().any(|op| op.jump_target().is_some()) {
        return false;
    }
    let n = shader.num_regs;
    let live = &mut scratch.ok;
    live.clear();
    live.resize(n, false);
    for op in &shader.ops {
        mark_reads(op, &mut live[..], true);
    }
    let keep = &mut scratch.leader;
    keep.clear();
    keep.resize(shader.setup_ops.len(), true);
    let writes = &mut scratch.writes_buf;
    for i in (0..shader.setup_ops.len()).rev() {
        let op = shader.setup_ops[i];
        if op.is_root() {
            mark_reads(&op, &mut live[..], true);
            continue;
        }
        writes.clear();
        op.collect_writes(writes);
        let all_dead = !writes.is_empty()
            && writes
                .iter()
                .all(|&r| !live.get(r as usize).copied().unwrap_or(true));
        if all_dead {
            keep[i] = false;
            continue;
        }
        mark_writes(&op, &mut live[..], false);
        mark_reads(&op, &mut live[..], true);
    }
    if keep.iter().all(|&k| k) {
        return false;
    }
    let mut index = 0;
    shader.setup_ops.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
    true
}

/// Removes non-root ops whose written registers are never read. One backward sweep over the read
/// relation replaces a whole-stream rescan per dropped chain link, so a dead chain collapses at
/// once instead of one op per pass.
#[inline(never)]
fn eliminate_dead_ops(ops: Vec<Op>, num_regs: usize, refs: &mut RegRefs) -> Vec<Op> {
    liveness(ops.as_slice(), num_regs, refs);
    if refs.keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &refs.keep)
}

/// Registers some surviving op reads, transitively: the closure from every op dead-op
/// elimination must keep. The linker uses it to tell a varying the fragment body reads from one
/// only dead code touches, since every `in` declaration emits its loads.
#[inline(never)]
pub fn live_registers(ops: &[Op], num_regs: usize) -> Vec<bool> {
    let mut refs = RegRefs::default();
    liveness(ops, num_regs, &mut refs);
    refs.live
}

/// Fills `refs.live` with every register a surviving op reads and `refs.keep` with every op that
/// survives, reusing the buffers across calls.
fn liveness(ops: &[Op], num_regs: usize, refs: &mut RegRefs) {
    let RegRefs {
        writes_any,
        write_ops,
        write_next,
        write_head,
        live,
        keep,
        queue,
        ..
    } = refs;
    writes_any.clear();
    writes_any.resize(ops.len(), false);
    write_ops.clear();
    write_next.clear();
    write_head.clear();
    write_head.resize(num_regs, u32::MAX);
    for (i, op) in ops.iter().enumerate() {
        let mut wrote = 0u32;
        macro_rules! one {
            ($r:expr) => {{
                wrote += 1;
                let idx = write_ops.len() as u32;
                write_ops.push(i as u32);
                match write_head.get_mut($r as usize) {
                    Some(head) => {
                        write_next.push(*head);
                        *head = idx;
                    }
                    None => write_next.push(u32::MAX),
                }
            }};
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {{
                wrote += 1;
                for k in 0..$n {
                    let idx = write_ops.len() as u32;
                    write_ops.push(i as u32);
                    match write_head.get_mut($b.wrapping_add(k as u16) as usize) {
                        Some(head) => {
                            write_next.push(*head);
                            *head = idx;
                        }
                        None => write_next.push(u32::MAX),
                    }
                }
            }};
        }
        op_writes!(op, one, range);
        writes_any[i] = wrote != 0;
    }
    live.clear();
    live.resize(num_regs, false);
    keep.clear();
    keep.resize(ops.len(), false);
    queue.clear();
    for i in 0..ops.len() {
        if !writes_any[i] || ops[i].is_writing_root() {
            mark_op_live(i, ops, live, keep, queue);
        }
    }
    while let Some(r) = queue.pop() {
        let mut node = write_head.get(r as usize).copied().unwrap_or(u32::MAX);
        while node != u32::MAX {
            let i = write_ops[node as usize] as usize;
            if !keep[i] {
                mark_op_live(i, ops, live, keep, queue);
            }
            node = write_next[node as usize];
        }
    }
}

/// Keeps op `i` and marks every register it reads live, queuing each newly live register.
fn mark_op_live(i: usize, ops: &[Op], live: &mut [bool], keep: &mut [bool], queue: &mut Vec<u16>) {
    keep[i] = true;
    ops[i].mark_live_reads(live, queue);
}

/// Ops that end a straight-line block for dead-store elimination.
fn is_dead_store_barrier(op: &Op) -> bool {
    op.is_control()
        || matches!(
            op,
            Op::Discard
                | Op::ReturnVec4 { .. }
                | Op::StoreOutput { .. }
                | Op::StoreRegIndexed { .. }
        )
}

/// Drops unmasked pure ops whose every destination is unconditionally overwritten later in the
/// same straight-line block, so no read can observe the dropped value.
#[inline(never)]
fn eliminate_dead_stores(ops: Vec<Op>, num_regs: usize, scratch: &mut Scratch) -> Vec<Op> {
    if ops.is_empty() {
        return ops;
    }
    let Scratch {
        targets,
        block_of,
        leader,
        written,
        writes_buf,
        ..
    } = scratch;
    fill_jump_targets(&ops, targets);
    block_of.clear();
    block_of.resize(ops.len(), 0);
    let mut id = 0usize;
    for i in 0..ops.len() {
        if i > 0 && (targets[i] || is_dead_store_barrier(&ops[i - 1])) {
            id += 1;
        }
        block_of[i] = id;
    }
    written.clear();
    written.resize(num_regs, false);
    leader.clear();
    leader.resize(ops.len(), true);
    let mut current = usize::MAX;
    for i in (0..ops.len()).rev() {
        if block_of[i] != current {
            written.fill(false);
            current = block_of[i];
        }
        let op = ops[i];
        if is_dead_store_barrier(&op) {
            continue;
        }
        writes_buf.clear();
        op.collect_writes(writes_buf);
        let masked = !op.writes_all_lanes();
        let all_dead = !writes_buf.is_empty()
            && writes_buf
                .iter()
                .all(|&r| written.get(r as usize).copied().unwrap_or(false));
        if !op.is_root() && !masked && all_dead {
            leader[i] = false;
            continue;
        }
        if masked {
            for &r in writes_buf.iter() {
                set_flag(written, r, false);
            }
        } else {
            for &r in writes_buf.iter() {
                set_flag(written, r, true);
            }
        }
        mark_reads(&op, written, false);
    }
    if leader.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, leader.as_slice())
}

/// Drops unmasked pure ops in a straight-line stream whose written registers are never read
/// afterwards. Branch-free shaders have no cross-block live-out, so one backward sweep over the
/// stream proves each write dead; a conservative global liveness keeps any writer of a register
/// that is live anywhere, which leaves dead writes into reused registers behind.
#[inline(never)]
fn eliminate_dead_writes(ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    if ops.is_empty()
        || ops
            .iter()
            .any(|op| op.is_control() && !matches!(op, Op::ReturnVec4 { .. }))
    {
        return ops;
    }
    let mut live = vec![false; num_regs];
    let mut keep = vec![true; ops.len()];
    let mut writes = Vec::new();
    for i in (0..ops.len()).rev() {
        let op = ops[i];
        let root = op.is_root() || op.is_writing_root();
        writes.clear();
        op.collect_writes(&mut writes);
        let all_lanes = op.writes_all_lanes();
        if !root
            && all_lanes
            && !writes.is_empty()
            && !matches!(op, Op::UniformSpan { .. })
            && writes
                .iter()
                .all(|&r| !live.get(r as usize).copied().unwrap_or(true))
        {
            keep[i] = false;
            continue;
        }
        if all_lanes {
            op.mark_writes_into(&mut live, false);
        } else {
            // A masked write keeps inactive lanes, so the old destination stays live.
            op.mark_writes_into(&mut live, true);
        }
        op.mark_reads_into(&mut live, true);
    }
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// Drops a vertex `StoreOutput` that a later store to the same slot in the same straight-line
/// block overwrites unconditionally. Fragment stores are lane-masked, so an inactive lane would
/// keep the earlier value; only the vertex stage can retire one. Control ops end a block, so a
/// store before an early return or inside a branch is never dropped.
#[inline(never)]
fn eliminate_dead_output_stores(ops: Vec<Op>, stage: ShaderStage) -> Vec<Op> {
    if stage != ShaderStage::Vertex || ops.is_empty() {
        return ops;
    }
    let blocks = block_ids(&ops);
    let max_slot = ops
        .iter()
        .filter_map(|op| match *op {
            Op::StoreOutput { slot, .. } => Some(slot as usize),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let mut seen = vec![false; max_slot + 1];
    let mut keep = vec![true; ops.len()];
    let mut current = u32::MAX;
    for i in (0..ops.len()).rev() {
        if blocks[i] != current {
            seen.fill(false);
            current = blocks[i];
        }
        let Op::StoreOutput { slot, .. } = ops[i] else {
            continue;
        };
        let slot = slot as usize;
        if seen[slot] {
            keep[i] = false;
        } else {
            seen[slot] = true;
        }
    }
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// One packed stage transfer when `run` is a `LoadInput`/`StoreOutput` run of 2..=4 ops whose
/// destinations and slots both advance by one. The caller guarantees no jump enters the run.
fn try_pack_transfer(run: &[Op], num_regs: usize) -> Option<Op> {
    let count = run.len() as u8;
    let (base, slot0) = match run[0] {
        Op::LoadInput { dst, slot } => (dst, slot),
        Op::StoreOutput { src, slot } => (src, slot),
        _ => return None,
    };
    let load = matches!(run[0], Op::LoadInput { .. });
    for (k, op) in run.iter().enumerate().skip(1) {
        let (reg, slot) = match *op {
            Op::LoadInput { dst, slot } if load => (dst, slot),
            Op::StoreOutput { src, slot } if !load => (src, slot),
            _ => return None,
        };
        if reg != base.checked_add(k as u16)? || slot != slot0.checked_add(k as u16)? {
            return None;
        }
    }
    if usize::from(base) + run.len() > num_regs {
        return None;
    }
    Some(if load {
        Op::VecLoadInput {
            dst: base,
            slot: slot0,
            count,
        }
    } else {
        Op::VecStoreOutput {
            src: base,
            slot: slot0,
            count,
        }
    })
}

/// Coalesces adjacent stage transfers of 4, 3, or 2 ops, refusing any run a jump enters.
#[inline(never)]
fn pack_transfer_runs(ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    let has_run = ops.windows(2).any(|w| {
        matches!(
            (w[0], w[1]),
            (Op::LoadInput { .. }, Op::LoadInput { .. })
                | (Op::StoreOutput { .. }, Op::StoreOutput { .. })
        )
    });
    if !has_run {
        return ops;
    }
    let targets = collect_jump_targets(&ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        let mut packed = None;
        for width in [4usize, 3, 2] {
            let end = i + width;
            if end <= ops.len() && !targets[i + 1..end].contains(&true) {
                if let Some(op) = try_pack_transfer(&ops[i..end], num_regs) {
                    packed = Some((end, op));
                    break;
                }
            }
        }
        if let Some((end, op)) = packed {
            for slot in &mut remap[i + 1..end] {
                *slot = out.len() as u32;
            }
            out.push(op);
            i = end;
        } else {
            out.push(ops[i]);
            i += 1;
        }
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Drops overwritten vertex stores, then packs adjacent loads and stores into vec forms.
#[inline(never)]
fn pack_stage_transfers(shader: &mut CompiledShader) {
    let ops = eliminate_dead_output_stores(std::mem::take(&mut shader.ops), shader.stage);
    shader.ops = pack_transfer_runs(ops, shader.num_regs);
}

/// The pure ops `CseKey` distinguishes.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum CseOp {
    Neg,
    Not,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Sqrt,
    Rsqrt,
    Abs,
    Floor,
    Fract,
    Exp,
    Exp2,
    Log,
    Log2,
    Sign,
    Trunc,
    Ceil,
    Round,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    FloorMod,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    Step,
    And,
    Or,
    Min,
    Max,
    Pow,
    Atan2,
    Dot3,
    Norm3,
    Cross3,
    MulAdd,
    Clamp,
    Select,
    TextureSize2D,
    TextureSize3D,
}

/// A pure expression's identity for common-subexpression elimination.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CseKey {
    op: CseOp,
    a: u16,
    b: u16,
    c: u16,
    sampler: u8,
}

impl Hash for CseKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        let packed = (u64::from(self.op as u8) << 56)
            | (u64::from(self.sampler) << 48)
            | (u64::from(self.a) << 32)
            | (u64::from(self.b) << 16)
            | u64::from(self.c);
        state.write_u64(packed);
    }
}

impl CseKey {
    fn unary(op: CseOp, a: u16) -> Self {
        Self {
            op,
            a,
            b: 0,
            c: 0,
            sampler: 0,
        }
    }

    fn binary(op: CseOp, a: u16, b: u16) -> Self {
        Self {
            op,
            a,
            b,
            c: 0,
            sampler: 0,
        }
    }

    /// Binary key for operations whose operand order cannot change their result bits.
    fn comm(op: CseOp, a: u16, b: u16) -> Self {
        Self {
            op,
            a: a.min(b),
            b: a.max(b),
            c: 0,
            sampler: 0,
        }
    }

    fn ternary(op: CseOp, a: u16, b: u16, c: u16) -> Self {
        Self {
            op,
            a,
            b,
            c,
            sampler: 0,
        }
    }

    /// Key for a `textureSize` query: the sampler and `lod` register identify the result.
    fn texture_size(op: CseOp, sampler: u8, lod: u16) -> Self {
        Self {
            op,
            a: lod,
            b: 0,
            c: 0,
            sampler,
        }
    }

    /// The key of `op` and the register it writes, if `op` is pure and unmasked.
    fn of(op: &Op) -> Option<(CseKey, u16)> {
        use CseOp::*;
        let (key, dst) = match *op {
            Op::Neg { dst, src } => (CseKey::unary(Neg, src), dst),
            Op::Not { dst, src } => (CseKey::unary(Not, src), dst),
            Op::Sin { dst, src } => (CseKey::unary(Sin, src), dst),
            Op::Cos { dst, src } => (CseKey::unary(Cos, src), dst),
            Op::Tan { dst, src } => (CseKey::unary(Tan, src), dst),
            Op::Asin { dst, src } => (CseKey::unary(Asin, src), dst),
            Op::Acos { dst, src } => (CseKey::unary(Acos, src), dst),
            Op::Atan { dst, src } => (CseKey::unary(Atan, src), dst),
            Op::Sinh { dst, src } => (CseKey::unary(Sinh, src), dst),
            Op::Cosh { dst, src } => (CseKey::unary(Cosh, src), dst),
            Op::Tanh { dst, src } => (CseKey::unary(Tanh, src), dst),
            Op::Sqrt { dst, src } => (CseKey::unary(Sqrt, src), dst),
            Op::Rsqrt { dst, src } => (CseKey::unary(Rsqrt, src), dst),
            Op::Abs { dst, src } => (CseKey::unary(Abs, src), dst),
            Op::Floor { dst, src } => (CseKey::unary(Floor, src), dst),
            Op::Fract { dst, src } => (CseKey::unary(Fract, src), dst),
            Op::Exp { dst, src } => (CseKey::unary(Exp, src), dst),
            Op::Exp2 { dst, src } => (CseKey::unary(Exp2, src), dst),
            Op::Log { dst, src } => (CseKey::unary(Log, src), dst),
            Op::Log2 { dst, src } => (CseKey::unary(Log2, src), dst),
            Op::Sign { dst, src } => (CseKey::unary(Sign, src), dst),
            Op::Trunc { dst, src } => (CseKey::unary(Trunc, src), dst),
            Op::Ceil { dst, src } => (CseKey::unary(Ceil, src), dst),
            Op::Round { dst, src } => (CseKey::unary(Round, src), dst),
            Op::Add { dst, a, b } => (CseKey::comm(Add, a, b), dst),
            Op::Mul { dst, a, b } => (CseKey::comm(Mul, a, b), dst),
            Op::Min { dst, a, b } => (CseKey::binary(Min, a, b), dst),
            Op::Max { dst, a, b } => (CseKey::binary(Max, a, b), dst),
            Op::And { dst, a, b } => (CseKey::comm(And, a, b), dst),
            Op::Or { dst, a, b } => (CseKey::comm(Or, a, b), dst),
            Op::Eq { dst, a, b } => (CseKey::comm(Eq, a, b), dst),
            Op::Ne { dst, a, b } => (CseKey::comm(Ne, a, b), dst),
            Op::Dot3 { dst, a, b } => (CseKey::comm(Dot3, a, b), dst),
            Op::Norm3 { dst, src } => (CseKey::unary(Norm3, src), dst),
            Op::Cross3 { dst, a, b } => (CseKey::binary(Cross3, a, b), dst),
            Op::Sub { dst, a, b } => (CseKey::binary(Sub, a, b), dst),
            Op::Div { dst, a, b } => (CseKey::binary(Div, a, b), dst),
            Op::Mod { dst, a, b } => (CseKey::binary(Mod, a, b), dst),
            Op::FloorMod { dst, a, b } => (CseKey::binary(FloorMod, a, b), dst),
            Op::Lt { dst, a, b } => (CseKey::binary(Lt, a, b), dst),
            Op::Le { dst, a, b } => (CseKey::binary(Le, a, b), dst),
            Op::Gt { dst, a, b } => (CseKey::binary(Gt, a, b), dst),
            Op::Ge { dst, a, b } => (CseKey::binary(Ge, a, b), dst),
            Op::Step { dst, edge, x } => (CseKey::binary(Step, edge, x), dst),
            Op::Pow { dst, a, b } => (CseKey::binary(Pow, a, b), dst),
            Op::Atan2 { dst, y, x } => (CseKey::binary(Atan2, y, x), dst),
            Op::MulAdd { dst, a, b, c } => (CseKey::ternary(MulAdd, a.min(b), a.max(b), c), dst),
            Op::Clamp { dst, x, lo, hi } => (CseKey::ternary(Clamp, x, lo, hi), dst),
            Op::Select { dst, cond, t, f } => (CseKey::ternary(Select, cond, t, f), dst),
            Op::TextureSize2D { dst, sampler, lod } => {
                (CseKey::texture_size(TextureSize2D, sampler, lod), dst)
            }
            Op::TextureSize3D { dst, sampler, lod } => {
                (CseKey::texture_size(TextureSize3D, sampler, lod), dst)
            }
            _ => return None,
        };
        Some((key, dst))
    }

    /// True if the expression reads `r`, directly or as part of a register range.
    fn reads(self, r: u16) -> bool {
        let in_range = |base: u16| r >= base && r < base.saturating_add(3);
        match self.op {
            CseOp::Dot3 => in_range(self.a) || in_range(self.b),
            CseOp::Norm3 => in_range(self.a),
            CseOp::Cross3 => in_range(self.a) || in_range(self.b),
            CseOp::TextureSize2D | CseOp::TextureSize3D => self.a == r,
            _ => self.a == r || self.b == r || self.c == r,
        }
    }

    /// Registers the expression writes: `Norm3`/`Cross3` produce a contiguous vec3, and
    /// `textureSize` produces two or three dimensions.
    fn dst_width(self) -> u16 {
        match self.op {
            CseOp::Norm3 | CseOp::Cross3 | CseOp::TextureSize3D => 3,
            CseOp::TextureSize2D => 2,
            _ => 1,
        }
    }

    /// True if any register the expression writes is one of its own inputs.
    fn reads_dst(self, dst: u16) -> bool {
        (0..self.dst_width()).any(|k| self.reads(dst.wrapping_add(k)))
    }

    /// Visits every register the expression reads, expanding vec3 ranges like `reads` does.
    fn for_each_read_reg(self, mut f: impl FnMut(u16)) {
        match self.op {
            CseOp::Dot3 | CseOp::Cross3 => {
                for_each_lane3(self.a, &mut f);
                for_each_lane3(self.b, &mut f);
            }
            CseOp::Norm3 => for_each_lane3(self.a, &mut f),
            CseOp::TextureSize2D | CseOp::TextureSize3D => f(self.a),
            _ => {
                f(self.a);
                f(self.b);
                f(self.c);
            }
        }
    }
}

/// Visits `base..base + 3` clipped to the register space, matching `CseKey::reads`' range test.
fn for_each_lane3(base: u16, f: &mut impl FnMut(u16)) {
    let end = base.saturating_add(3);
    let mut r = base;
    while r < end {
        f(r);
        match r.checked_add(1) {
            Some(next) => r = next,
            None => break,
        }
    }
}

/// Visits the `width` registers an expression writes at `dst`, matching `invalidate`'s range.
fn for_each_dst_reg(dst: u16, width: u16, f: &mut impl FnMut(u16)) {
    let end = dst.saturating_add(width);
    let mut r = dst;
    while r < end {
        f(r);
        match r.checked_add(1) {
            Some(next) => r = next,
            None => break,
        }
    }
}

/// Most register dependencies one available expression records: six vec3 inputs plus three
/// outputs.
const CSE_DEPS: usize = 9;

/// One available expression: the register holding it plus the write version of every register it
/// reads or writes, so a later write invalidates it in O(1) instead of scanning the whole map.
#[derive(Clone, Copy)]
struct CseEntry {
    dst: u16,
    epoch: u32,
    vers: [u32; CSE_DEPS],
}

impl CseEntry {
    fn new(key: CseKey, dst: u16, ver: &[u32], epoch: u32) -> Self {
        let mut vers = [0u32; CSE_DEPS];
        let mut slot = 0usize;
        let mut too_wide = false;
        let mut push = |r: u16| {
            if slot < CSE_DEPS {
                vers[slot] = ver.get(r as usize).copied().unwrap_or(0);
            } else {
                too_wide = true;
            }
            slot += 1;
        };
        key.for_each_read_reg(&mut push);
        for_each_dst_reg(dst, key.dst_width(), &mut push);
        Self {
            dst,
            epoch: if too_wide { 0 } else { epoch },
            vers,
        }
    }

    /// True while no register the expression reads or holds has been written since it was found.
    fn valid(&self, key: CseKey, ver: &[u32]) -> bool {
        let mut slot = 0usize;
        let mut ok = true;
        let mut check = |r: u16| {
            if slot < CSE_DEPS {
                ok &= ver.get(r as usize).copied().unwrap_or(0) == self.vers[slot];
            } else {
                ok = false;
            }
            slot += 1;
        };
        key.for_each_read_reg(&mut check);
        for_each_dst_reg(self.dst, key.dst_width(), &mut check);
        ok && slot <= CSE_DEPS
    }
}

/// Bumps the write version of every register `op` writes, invalidating stamped entries.
fn bump_writes(op: &Op, ver: &mut [u32]) {
    op.bump_writes_into(ver);
}

/// Bumps the write version of the contiguous `dst..dst + width` range a pure `CseKey` writes,
/// matching `op_writes!` without re-matching the op.
fn bump_cse_writes(dst: u16, width: u16, ver: &mut [u32]) {
    for k in 0..width {
        bump_reg(ver, dst.wrapping_add(k));
    }
}

/// Replaces a pure expression that recomputes one already available in the same straight-line
/// block with a `Mov` of the earlier result.
#[inline(never)]
fn eliminate_common_subexprs(ops: &mut [Op], num_regs: usize, scratch: &mut Scratch) -> bool {
    let Scratch {
        ver,
        cse,
        targets,
        control,
        ..
    } = scratch;
    let (has_targets, has_control, _) = scan_targets_and_control(ops, targets, control);
    let check_blocks = has_targets || has_control;
    ver.clear();
    ver.resize(num_regs, 0);
    cse.clear();
    let mut changed = false;
    let mut epoch = 1u32;
    for (i, op) in ops.iter_mut().enumerate() {
        if check_blocks && ((has_targets && targets[i]) || (has_control && control[i])) {
            epoch += 1;
        }
        let Some((key, dst)) = CseKey::of(op) else {
            bump_writes(op, ver);
            continue;
        };
        let width = key.dst_width();
        match cse.entry(key) {
            Entry::Occupied(mut slot) => {
                let entry = *slot.get();
                if entry.epoch == epoch && entry.valid(key, ver) {
                    let prev_dst = entry.dst;
                    let safe =
                        width == 1 || prev_dst >= dst || prev_dst.saturating_add(width) <= dst;
                    if safe {
                        *op = if width == 1 {
                            Op::Mov { dst, src: prev_dst }
                        } else {
                            Op::VecMov {
                                count: width as u8,
                                dst,
                                src: prev_dst,
                            }
                        };
                        bump_cse_writes(dst, width, ver);
                        changed = true;
                        continue;
                    }
                }
                bump_cse_writes(dst, width, ver);
                // An op that overwrites one of its own inputs leaves `dst` holding a value the
                // key no longer describes, so it cannot stand in for a later copy of it.
                if !key.reads_dst(dst) {
                    *slot.get_mut() = CseEntry::new(key, dst, ver, epoch);
                }
            }
            Entry::Vacant(slot) => {
                bump_cse_writes(dst, width, ver);
                if !key.reads_dst(dst) {
                    slot.insert(CseEntry::new(key, dst, ver, epoch));
                }
            }
        }
    }
    changed
}

/// Fuses `Mul { dst: t, a, b }` into the single later `Add` that reads `t` in the same block,
/// provided nothing in between writes `a`, `b` or `t`.
#[inline(never)]
fn fuse_mul_add(mut ops: Vec<Op>, use_count: &[u32], write_count: &[u32]) -> Vec<Op> {
    let mut has_mul = false;
    let mut has_add = false;
    for op in &ops {
        match op {
            Op::Mul { .. } => has_mul = true,
            Op::Add { .. } => has_add = true,
            _ => {}
        }
        if has_mul && has_add {
            break;
        }
    }
    if !has_mul || !has_add {
        return ops;
    }
    let blocks = block_ids(&ops);
    let mut keep = vec![true; ops.len()];
    for i in 0..ops.len() {
        let Op::Mul { dst: t, a, b } = ops[i] else {
            continue;
        };
        let once = |counts: &[u32]| counts.get(t as usize).copied() == Some(1);
        if !once(use_count) || !once(write_count) {
            continue;
        }
        let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
        for j in i + 1..stop {
            if blocks[j] != blocks[i] {
                break;
            }
            if let Op::Add { dst, a: aa, b: bb } = ops[j] {
                if aa == t || bb == t {
                    let c = if aa == t { bb } else { aa };
                    ops[j] = Op::MulAdd { dst, a, b, c };
                    keep[i] = false;
                    break;
                }
            }
            let reads_t = ops[j].reads_reg(t);
            let clobbers = ops[j].writes_reg(a) || ops[j].writes_reg(b) || ops[j].writes_reg(t);
            if reads_t || clobbers {
                break;
            }
        }
    }
    retain_ops(ops, &keep)
}

/// Computes a value at its store: for `Mov { dst: d, src: t }` (or `MaskedMov`) where `t` is
/// written once and read only by the store, the op writing `t` earlier in the same block moves
/// to the store and writes `d` directly (or becomes its masked form).
#[inline(never)]
fn sink_into_stores(mut ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    if !ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. } | Op::MaskedMov { .. }))
    {
        return ops;
    }
    let reads = count_reads(&ops, num_regs);
    let writes = count_writes(&ops, num_regs);
    let blocks = block_ids(&ops);
    let mut keep = vec![true; ops.len()];
    let mut op_reads = Vec::new();
    for j in 0..ops.len() {
        let (d, t, masked) = match ops[j] {
            Op::Mov { dst, src } => (dst, src, false),
            Op::MaskedMov { dst, src } => (dst, src, true),
            _ => continue,
        };
        if reads.get(t as usize).copied() != Some(1) || writes.get(t as usize).copied() != Some(1) {
            continue;
        }
        let start = j.saturating_sub(MAX_LOCAL_SCAN);
        for i in (start..j).rev() {
            if blocks[i] != blocks[j] {
                break;
            }
            if !keep[i] {
                continue;
            }
            if !ops[i].writes_reg(t) {
                continue;
            }
            let sunk = if masked {
                ops[i].masked_into(d)
            } else {
                ops[i].retargeted(d)
            };
            let Some(sunk) = sunk else { break };
            let mut inputs_clobbered = false;
            op_reads.clear();
            ops[i].collect_reads(&mut op_reads);
            for &r in &op_reads {
                if ops[i + 1..j]
                    .iter()
                    .zip(&keep[i + 1..j])
                    .any(|(op, &k)| k && op.writes_reg(r))
                {
                    inputs_clobbered = true;
                    break;
                }
            }
            if !inputs_clobbered {
                ops[j] = sunk;
                keep[i] = false;
            }
            break;
        }
    }
    retain_ops(ops, &keep)
}

/// Moves pure ops that read only invariant registers out of the per-invocation loop, from any
/// position including loop bodies and masked blocks: such an op writes all lanes of a register
/// nothing else writes, so computing it once up front yields the value every execution would.
#[inline(never)]
fn hoist_invariant_ops(
    ops: Vec<Op>,
    write_count: &[u32],
    invariant: &mut [bool],
) -> (Vec<Op>, Vec<Op>) {
    let mut hoisted = Vec::new();
    let mut kept: Vec<Op> = Vec::new();
    let mut remap: Vec<u32> = Vec::new();
    let mut copying = false;
    let mut writes = Vec::new();
    let mut reads = Vec::new();

    for (idx, &op) in ops.iter().enumerate() {
        let mut can_hoist = op.is_pure_hoistable();
        if can_hoist {
            writes.clear();
            op.collect_writes(&mut writes);
            if writes
                .iter()
                .any(|&r| write_count.get(r as usize).copied().unwrap_or(2) != 1)
            {
                can_hoist = false;
            }
            reads.clear();
            op.collect_reads(&mut reads);
            if reads
                .iter()
                .any(|&r| !invariant.get(r as usize).copied().unwrap_or(false))
            {
                can_hoist = false;
            }
        }

        if can_hoist {
            if !copying {
                copying = true;
                kept = Vec::with_capacity(ops.len());
                kept.extend_from_slice(&ops[..idx]);
                remap = Vec::with_capacity(ops.len() + 1);
                remap.extend(0..=idx as u32);
            } else {
                remap.push(kept.len() as u32);
            }
            op.mark_writes_into(invariant, true);
            hoisted.push(op);
        } else if copying {
            remap.push(kept.len() as u32);
            kept.push(op);
        }
    }
    if !copying {
        return (hoisted, ops);
    }
    remap.push(kept.len() as u32);
    remap_targets(&mut kept, &remap);
    (hoisted, kept)
}

fn is_loop_invariant_op(op: &Op) -> bool {
    // Transcendentals skip inactive quads, whose old values may still be read later.
    let quad_masked = matches!(
        op,
        Op::Sin { .. }
            | Op::Cos { .. }
            | Op::SinCos { .. }
            | Op::Tan { .. }
            | Op::Asin { .. }
            | Op::Acos { .. }
            | Op::Atan { .. }
            | Op::Sinh { .. }
            | Op::Cosh { .. }
            | Op::Tanh { .. }
            | Op::Exp { .. }
            | Op::Exp2 { .. }
            | Op::Log { .. }
            | Op::Log2 { .. }
            | Op::Pow { .. }
            | Op::Atan2 { .. }
    );
    !quad_masked
        && (op.is_pure_hoistable()
            || matches!(
                op,
                Op::LoadInput { .. }
                    | Op::LoadBuiltin { .. }
                    | Op::VecMov { .. }
                    | Op::VecBin { .. }
                    | Op::VecBinS { .. }
                    | Op::VecUn { .. }
                    | Op::VecFmadd { .. }
                    | Op::VecFmaddS { .. }
                    | Op::VecFmsubS { .. }
                    | Op::VecSelect { .. }
            ))
}

/// Hoists only definitions that dominate their loop-local uses, including on zero-trip loops.
#[inline(never)]
fn hoist_loop_invariants(shader: &mut CompiledShader) {
    let mut loops: Vec<(usize, usize)> = shader
        .ops
        .iter()
        .enumerate()
        .filter_map(|(end, op)| match *op {
            Op::LoopEnd { target } if (target as usize) < end => Some((target as usize, end)),
            _ => None,
        })
        .collect();
    // Hoisting is a heuristic: a shader with more loops than this would pay a whole-stream rescan
    // per loop, so its bodies keep their ops instead. That only loses optimization.
    if loops.is_empty() || loops.len() > MAX_HOIST_LOOPS {
        return;
    }
    loops.sort_by_key(|&(start, end)| end - start);
    let mut structured = vec![true; loops.len()];
    let mut by_start: Vec<usize> = (0..loops.len()).collect();
    by_start.sort_unstable_by_key(|&i| (loops[i].0, core::cmp::Reverse(loops[i].1)));
    let mut open: Vec<usize> = Vec::with_capacity(loops.len());
    for idx in by_start {
        let (c, d) = loops[idx];
        while let Some(&top) = open.last() {
            let (a, b) = loops[top];
            if b < c {
                open.pop();
                continue;
            }
            if a < c && d < b {
                break;
            }
            structured[top] = false;
            structured[idx] = false;
            if b <= d {
                open.pop();
                continue;
            }
            break;
        }
        open.push(idx);
    }
    let n = shader.num_regs;
    let mut defs = count_writes(&shader.ops, n);
    for op in &shader.setup_ops {
        op.bump_writes_into(&mut defs);
    }
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        defs[r as usize] += 1;
    }
    let mut indexed = vec![false; n];
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        if matches!(op, Op::LoadRegIndexed { .. } | Op::StoreRegIndexed { .. }) {
            op.mark_reads_into(&mut indexed, true);
            op.mark_writes_into(&mut indexed, true);
        }
    }
    // Reused per loop: `n` is the register count, so clearing costs the same as allocating.
    let mut written = vec![false; n];
    let mut outside = vec![false; n];
    let mut earlier_reads = vec![false; n];
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    let mut hoisted = Vec::new();
    let mut removed: Vec<usize> = Vec::new();

    for loop_index in 0..loops.len() {
        if !structured[loop_index] {
            continue;
        }
        let (start, end) = loops[loop_index];
        let ops = &shader.ops;
        written.fill(false);
        outside.copy_from_slice(&indexed);
        let mut bad_jump = false;
        for (i, op) in ops.iter().enumerate() {
            if let Some(target) = op.jump_target() {
                let target = target as usize;
                if !(start..=end).contains(&i) && target > start && target <= end {
                    bad_jump = true;
                }
            }
            if (start..=end).contains(&i) {
                op.mark_writes_into(&mut written, true);
                bad_jump |= matches!(op, Op::Jump { .. });
            } else {
                op.mark_reads_into(&mut outside, true);
            }
        }
        if bad_jump {
            continue;
        }
        earlier_reads.fill(false);
        for op in &shader.setup_ops {
            op.mark_reads_into(&mut outside, true);
        }

        hoisted.clear();
        removed.clear();
        // After a conditional transfer, a definition may not dominate its loop-local uses.
        let mut blocked = false;
        for (i, &op) in ops.iter().enumerate().take(end + 1).skip(start) {
            let header = matches!(op, Op::LoopPush { exit, .. } | Op::LoopLt { exit, .. }
                | Op::LoopLtAnd { exit, .. } if exit as usize == end + 1);
            let mut eligible = !blocked && is_loop_invariant_op(&op);
            writes.clear();
            op.collect_writes(&mut writes);
            for &r in &writes {
                let r = r as usize;
                eligible &= defs[r] == 1 && !outside[r] && !earlier_reads[r];
            }
            reads.clear();
            op.collect_reads(&mut reads);
            for &r in &reads {
                eligible &= !written[r as usize];
            }
            if eligible && !writes.is_empty() {
                for &r in &writes {
                    set_flag(&mut written, r, false);
                }
                hoisted.push(op);
                removed.push(i);
            }
            for &r in &reads {
                set_flag(&mut earlier_reads, r, true);
            }
            if !header && (op.is_control() || matches!(op, Op::Discard)) {
                blocked = true;
            }
        }
        if hoisted.is_empty() {
            continue;
        }
        let mut remove = vec![false; ops.len()];
        for &i in &removed {
            remove[i] = true;
        }

        let mut before = vec![0u32; ops.len() + 1];
        let mut out = Vec::with_capacity(ops.len());
        for (i, &op) in ops.iter().enumerate() {
            before[i] = out.len() as u32;
            if i == start {
                out.extend_from_slice(&hoisted);
            }
            if !remove[i] {
                out.push(op);
            }
        }
        before[ops.len()] = out.len() as u32;
        let mut inside = before.clone();
        // Back edges skip the preheader; entries from outside execute it.
        inside[start] += hoisted.len() as u32;
        let mut output_index = 0;
        for (i, _) in ops.iter().enumerate() {
            if i == start {
                output_index += hoisted.len();
            }
            if !remove[i] {
                out[output_index].remap_target(if (start..=end).contains(&i) {
                    &inside
                } else {
                    &before
                });
                output_index += 1;
            }
        }
        for (s, e) in loops.iter_mut().skip(loop_index + 1) {
            *s = before[*s] as usize;
            *e = before[*e] as usize;
        }
        shader.ops = out;
    }
}

/// Which fusion a `fuse_windows` pass applies to each candidate run.
#[derive(Clone, Copy)]
enum WindowFuse<'a> {
    Pair(&'a [u32]),
    LoopLtAnd(&'a [u32]),
}

/// Replaces each run of `width` adjacent ops (with no jump into its middle) by one fused op.
#[inline(never)]
fn fuse_windows(mut ops: Vec<Op>, width: usize, fuse: WindowFuse<'_>) -> Vec<Op> {
    let len = ops.len();
    let has_jumps = ops.iter().any(|op| op.jump_target().is_some());
    let targets = if has_jumps {
        collect_jump_targets(&ops)
    } else {
        Vec::new()
    };
    let mut remap = if has_jumps {
        vec![0u32; len + 1]
    } else {
        Vec::new()
    };
    let mut j = 0;
    let mut out = 0usize;
    while j < len {
        if has_jumps {
            remap[j] = out as u32;
        }
        let end = j + width;
        if end <= len && (!has_jumps || !targets[j + 1..end].contains(&true)) {
            let fused = match fuse {
                WindowFuse::Pair(use_count) => fuse_pair(ops[j], ops[j + 1], use_count),
                WindowFuse::LoopLtAnd(use_count) => {
                    fuse_loop_lt_and(ops[j], ops[j + 1], ops[j + 2], use_count)
                }
            };
            if let Some(fused) = fused {
                if has_jumps {
                    for slot in &mut remap[j + 1..end] {
                        *slot = out as u32;
                    }
                }
                ops[out] = fused;
                out += 1;
                j = end;
                continue;
            }
        }
        let op = ops[j];
        ops[out] = op;
        out += 1;
        j += 1;
    }
    ops.truncate(out);
    if has_jumps {
        remap[len] = out as u32;
        remap_targets(&mut ops, &remap);
    }
    ops
}

/// Fuses `if` bodies that end by clearing a flag with the gate after them.
/// - `if (c) <clear flag>;` keeps the gate: `MaskPush { cond, skip: pop }`, `MaskedMov { dst:
///   flag, src: 0 }`, `MaskPop`, then `MaskPush { cond: flag, skip }` becomes `ExitIf`.
/// - Any other body turns the same `MaskedMov`, `MaskPop` and `MaskPush` into `EndIfExit`.
#[inline(never)]
fn fuse_exits(ops: Vec<Op>, is_zero: &[bool]) -> Vec<Op> {
    if !ops.iter().any(|op| matches!(op, Op::MaskPush { .. })) {
        return ops;
    }
    let mut jumps_to = vec![0u32; ops.len() + 1];
    let mut only_empty_skips_to = vec![true; ops.len() + 1];
    for op in &ops {
        if let Some(t) = op.jump_target() {
            let slot = t as usize;
            if let Some(count) = jumps_to.get_mut(slot) {
                *count += 1;
            }
            let skips_when_empty = matches!(
                op,
                Op::MaskPush { .. }
                    | Op::IfCmp { .. }
                    | Op::MaskElse { .. }
                    | Op::ExitIf { .. }
                    | Op::ExitIfCmp { .. }
                    | Op::EndIfExit { .. }
            );
            if let Some(flag) = only_empty_skips_to.get_mut(slot) {
                *flag &= skips_when_empty;
            }
        }
    }
    let zero = |r: u16| is_zero.get(r as usize).copied().unwrap_or(false);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut j = 0;
    while j < ops.len() {
        remap[j] = out.len() as u32;
        if let Some(
            &[Op::MaskPush { cond, skip: pop }, Op::MaskedMov { dst: flag, src }, Op::MaskPop, Op::MaskPush { cond: gate, skip }],
        ) = ops.get(j..j + 4)
        {
            let inside_ok = jumps_to[j + 1] == 0 && jumps_to[j + 2] == 1 && jumps_to[j + 3] == 0;
            if pop as usize == j + 2 && gate == flag && zero(src) && inside_ok {
                for slot in &mut remap[j + 1..j + 4] {
                    *slot = out.len() as u32;
                }
                out.push(Op::ExitIf { cond, flag, skip });
                j += 4;
                continue;
            }
        }
        if let Some(
            &[Op::MaskedMov { dst: flag, src }, Op::MaskPop, Op::MaskPush { cond: gate, skip }],
        ) = ops.get(j..j + 3)
        {
            if gate == flag && zero(src) && only_empty_skips_to[j + 1] && jumps_to[j + 2] == 0 {
                for slot in &mut remap[j + 1..j + 3] {
                    *slot = out.len() as u32;
                }
                out.push(Op::EndIfExit { flag, skip });
                j += 3;
                continue;
            }
        }
        out.push(ops[j]);
        j += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Fuses a `Ge`/`Le` and the `And` with the constant `1.0` that consumes its mask into
/// `Op::Step`, the GLSL `step(edge, x)` as one op. The clustering pass groups the comparisons
/// and the `And`s apart, so the pair is matched by dataflow inside one straight-line block.
#[inline(never)]
fn fuse_steps(ops: Vec<Op>, consts: &RegMap<u32>) -> Vec<Op> {
    // `step` is the `And` with `1.0` that masks a comparison; without one there is no pair.
    if !ops.iter().any(|op| matches!(op, Op::And { .. })) {
        return ops;
    }
    let n = ops.len();
    let reads = count_reads(&ops, max_reg(&ops) + 1);
    let blocks = block_ids(&ops);
    let one_bits = 1.0f32.to_bits();
    let mut rewrite: Vec<Option<Op>> = vec![None; n];
    let mut deleted = vec![false; n];
    for (i, op) in ops.iter().enumerate() {
        let Op::And { dst, a, b } = *op else { continue };
        let mask = if consts.get(a) == Some(one_bits) {
            b
        } else if consts.get(b) == Some(one_bits) {
            a
        } else {
            continue;
        };
        // A second reader of the mask would lose the `0.0` lanes the `And` produced.
        if reads.get(mask as usize).copied().unwrap_or(0) != 1 {
            continue;
        }
        let mut def = None;
        let start = i.saturating_sub(MAX_LOCAL_SCAN);
        for j in (start..i).rev() {
            if blocks[j] != blocks[i] {
                break;
            }
            if ops[j].writes_reg(mask) {
                def = Some(j);
                break;
            }
        }
        let Some(j) = def else { continue };
        let (edge, x) = match ops[j] {
            Op::Ge {
                dst: d,
                a: x,
                b: edge,
            } if d == mask => (edge, x),
            Op::Le {
                dst: d,
                a: edge,
                b: x,
            } if d == mask => (edge, x),
            _ => continue,
        };
        // The fused op writes `dst` where the comparison sat, so nothing between may touch it.
        if ops[j + 1..i]
            .iter()
            .any(|op| op.reads_reg(dst) || op.writes_reg(dst))
        {
            continue;
        }
        rewrite[j] = Some(Op::Step { dst, edge, x });
        deleted[i] = true;
    }
    let mut out = Vec::with_capacity(n);
    for (i, &op) in ops.iter().enumerate() {
        out.push(rewrite[i].unwrap_or(op));
    }
    if deleted.iter().any(|&d| d) {
        // Deleting an op shifts every later index, including jump targets.
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        return retain_ops(out, &keep);
    }
    out
}

fn cmp_parts(op: Op) -> Option<(CmpOp, u16, u16, u16)> {
    match op {
        Op::Lt { dst, a, b } => Some((CmpOp::Lt, dst, a, b)),
        Op::Le { dst, a, b } => Some((CmpOp::Le, dst, a, b)),
        Op::Gt { dst, a, b } => Some((CmpOp::Gt, dst, a, b)),
        Op::Ge { dst, a, b } => Some((CmpOp::Ge, dst, a, b)),
        Op::Eq { dst, a, b } => Some((CmpOp::Eq, dst, a, b)),
        Op::Ne { dst, a, b } => Some((CmpOp::Ne, dst, a, b)),
        _ => None,
    }
}

fn fuse_pair(first: Op, second: Op, use_count: &[u32]) -> Option<Op> {
    let single_use = |r: u16| use_count.get(r as usize).copied().unwrap_or(2) == 1;
    match second {
        Op::LoopPush { cond: t, exit } if single_use(t) => match first {
            Op::Lt { dst, a, b } if dst == t => Some(Op::LoopLt { a, b, exit }),
            _ => None,
        },
        Op::MaskPush { cond: t, skip } if single_use(t) => cmp_parts(first)
            .filter(|&(_, dst, _, _)| dst == t)
            .map(|(op, _, a, b)| Op::IfCmp { op, a, b, skip }),
        Op::ExitIf {
            cond: t,
            flag,
            skip,
        } if single_use(t) => {
            cmp_parts(first)
                .filter(|&(_, dst, _, _)| dst == t)
                .map(|(op, _, a, b)| Op::ExitIfCmp {
                    op,
                    a,
                    b,
                    flag,
                    skip,
                })
        }
        Op::MaskedMov { dst, src: t } if single_use(t) => match first {
            Op::Add { dst: d0, a, b } if d0 == t => Some(Op::MaskedAdd { dst, a, b }),
            Op::Sub { dst: d0, a, b } if d0 == t => Some(Op::MaskedSub { dst, a, b }),
            Op::Mul { dst: d0, a, b } if d0 == t => Some(Op::MaskedMul { dst, a, b }),
            Op::MulAdd { dst: d0, a, b, c } if d0 == t => Some(Op::MaskedMulAdd { dst, a, b, c }),
            _ => None,
        },
        Op::Min { dst, a, b } => match first {
            Op::Max {
                dst: d0,
                a: x,
                b: lo,
            } if d0 == a && single_use(d0) => Some(Op::Clamp { dst, x, lo, hi: b }),
            Op::Max {
                dst: d0,
                a: x,
                b: lo,
            } if d0 == b && single_use(d0) => Some(Op::Clamp { dst, x, lo, hi: a }),
            _ => None,
        },
        // The second op must still read the input the first op read, so the first may not
        // overwrite it, and the two results must land in different registers.
        Op::Cos { dst: dc, src: s1 } => match first {
            Op::Sin { dst: ds, src: s0 } if s0 == s1 && ds != s0 && ds != dc => Some(Op::SinCos {
                dst_sin: ds,
                dst_cos: dc,
                src: s0,
            }),
            _ => None,
        },
        Op::Sin { dst: ds, src: s1 } => match first {
            Op::Cos { dst: dc, src: s0 } if s0 == s1 && dc != s0 && ds != dc => Some(Op::SinCos {
                dst_sin: ds,
                dst_cos: dc,
                src: s0,
            }),
            _ => None,
        },
        _ => None,
    }
}

/// Fuses a `Sin` and a `Cos` of one source anywhere in the same straight-line block, moving the
/// `SinCos` to the first occurrence. The source must survive to the second op and the second
/// destination must not be touched in between, so both results are valid before their uses.
#[inline(never)]
fn fuse_sincos(mut ops: Vec<Op>) -> Vec<Op> {
    // A fused pair needs one `Sin` and one `Cos` of the same source; without both, none exists.
    if !ops.iter().any(|op| matches!(op, Op::Sin { .. }))
        || !ops.iter().any(|op| matches!(op, Op::Cos { .. }))
    {
        return ops;
    }
    let blocks = block_ids(&ops);
    let mut deleted = vec![false; ops.len()];
    for i in 0..ops.len() {
        if deleted[i] {
            continue;
        }
        let (first, src) = match ops[i] {
            Op::Sin { dst, src } => (dst, src),
            Op::Cos { dst, src } => (dst, src),
            _ => continue,
        };
        if first == src {
            continue;
        }
        let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
        for j in i + 1..stop {
            if blocks[j] != blocks[i] {
                break;
            }
            let partner = match (ops[i], ops[j]) {
                (Op::Sin { .. }, Op::Cos { dst, src: s }) if s == src => dst,
                (Op::Cos { .. }, Op::Sin { dst, src: s }) if s == src => dst,
                _ => continue,
            };
            let mut ok = partner != src && partner != first;
            for op in &ops[i + 1..j] {
                ok &= !op.reads_reg(partner);
                ok &= !op.writes_reg(src) && !op.writes_reg(partner);
            }
            if !ok {
                continue;
            }
            let (dst_sin, dst_cos) = match ops[i] {
                Op::Sin { dst, .. } => (dst, partner),
                Op::Cos { dst, .. } => (partner, dst),
                _ => unreachable!("matched a Sin or Cos above"),
            };
            ops[i] = Op::SinCos {
                dst_sin,
                dst_cos,
                src,
            };
            deleted[j] = true;
            break;
        }
    }
    if deleted.iter().any(|&d| d) {
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        return retain_ops(ops, &keep);
    }
    ops
}

fn fuse_loop_lt_and(o0: Op, o1: Op, o2: Op, use_count: &[u32]) -> Option<Op> {
    let single_use = |r: u16| use_count.get(r as usize).copied().unwrap_or(2) == 1;
    match (o0, o1, o2) {
        (Op::Lt { dst: t, a, b }, Op::And { dst: u, a: x, b: y }, Op::LoopPush { cond, exit })
            if cond == u && single_use(t) && single_use(u) && (x == t) != (y == t) =>
        {
            let flag = if x == t { y } else { x };
            Some(Op::LoopLtAnd { a, b, flag, exit })
        }
        _ => None,
    }
}

fn bin_parts(op: Op) -> Option<(VecBinOp, u16, u16, u16)> {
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

fn un_parts(op: Op) -> Option<(VecUnOp, u16, u16)> {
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

/// Coalesces a run of `n` (2..=4) consecutive identical scalar ops over contiguous registers
/// into one `Vec*` op. Lanes execute in ascending order, so a source range aliasing an earlier
/// lane's destination is refused.
fn try_vectorize(run: &[Op]) -> Option<Op> {
    let n = run.len() as u16;
    let count = run.len() as u8;
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0 + n <= d0;
    let is_seq = |get: &dyn Fn(Op) -> Option<u16>| -> Option<u16> {
        let base = get(run[0])?;
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(op)? != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let is_same = |get: &dyn Fn(Op) -> Option<u16>| -> Option<u16> {
        let base = get(run[0])?;
        if run[1..].iter().all(|&op| get(op) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };

    match run[0] {
        Op::Mov { .. } => {
            let dst = is_seq(&|op| match op {
                Op::Mov { dst, .. } => Some(dst),
                _ => None,
            })?;
            let src = is_seq(&|op| match op {
                Op::Mov { src, .. } => Some(src),
                _ => None,
            })?;
            range_ok(dst, src).then_some(Op::VecMov { count, dst, src })
        }
        Op::MaskedMov { .. } => {
            let dst = is_seq(&|op| match op {
                Op::MaskedMov { dst, .. } => Some(dst),
                _ => None,
            })?;
            let src = is_seq(&|op| match op {
                Op::MaskedMov { src, .. } => Some(src),
                _ => None,
            })?;
            range_ok(dst, src).then_some(Op::VecMaskedMov { count, dst, src })
        }
        Op::Select { .. } => {
            let cond = is_same(&|op| match op {
                Op::Select { cond, .. } => Some(cond),
                _ => None,
            })?;
            let dst = is_seq(&|op| match op {
                Op::Select { dst, .. } => Some(dst),
                _ => None,
            })?;
            let t = is_seq(&|op| match op {
                Op::Select { t, .. } => Some(t),
                _ => None,
            })?;
            let f = is_seq(&|op| match op {
                Op::Select { f, .. } => Some(f),
                _ => None,
            })?;
            // One `VecSelect` reads the condition once, so a condition lane the run overwrites
            // would otherwise have been re-read after its own write.
            if u32::from(cond) >= u32::from(dst) && u32::from(cond) < u32::from(dst) + u32::from(n)
            {
                return None;
            }
            (range_ok(dst, t) && range_ok(dst, f)).then_some(Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f,
            })
        }
        Op::MulAdd { .. } => {
            vectorize_fmadd(run, count, n, false).or_else(|| vectorize_fmadd_vec(run, count, n))
        }
        Op::MaskedMulAdd { .. } => vectorize_fmadd(run, count, n, true),
        _ => {
            if let Some((kind, _, _, _)) = bin_parts(run[0]) {
                let dst = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.1))?;
                let a_seq = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2));
                let b_seq = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3));
                let a_same = is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2));
                let b_same = is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3));
                // `step(edge, x)` is not commutative: the edge operand always stays first.
                if kind == VecBinOp::Step {
                    if let (Some(edge), Some(x)) = (a_seq, b_seq) {
                        if range_ok(dst, edge) && range_ok(dst, x) {
                            return Some(Op::VecBin {
                                op: kind,
                                count,
                                dst,
                                a: edge,
                                b: x,
                            });
                        }
                    }
                    if let (Some(edge), Some(x)) = (a_seq, b_same) {
                        if range_ok(dst, edge) && scalar_ok(dst, x) {
                            return Some(Op::VecBinS {
                                op: kind,
                                count,
                                dst,
                                a: edge,
                                s: x,
                            });
                        }
                    }
                    if let (Some(x), Some(edge)) = (b_seq, a_same) {
                        if range_ok(dst, x) && scalar_ok(dst, edge) {
                            return Some(Op::VecBinS {
                                op: VecBinOp::StepR,
                                count,
                                dst,
                                a: x,
                                s: edge,
                            });
                        }
                    }
                    return None;
                }
                if let (Some(a), Some(b)) = (a_seq, b_seq) {
                    if range_ok(dst, a) && range_ok(dst, b) {
                        return Some(Op::VecBin {
                            op: kind,
                            count,
                            dst,
                            a,
                            b,
                        });
                    }
                }
                if let (Some(a), Some(s)) = (
                    a_seq,
                    is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3)),
                ) {
                    if range_ok(dst, a) && scalar_ok(dst, s) {
                        return Some(Op::VecBinS {
                            op: kind,
                            count,
                            dst,
                            a,
                            s,
                        });
                    }
                }
                let commutative = matches!(
                    kind,
                    VecBinOp::Add | VecBinOp::Mul | VecBinOp::Min | VecBinOp::Max
                );
                if commutative {
                    if let (Some(a), Some(s)) = (
                        b_seq,
                        is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2)),
                    ) {
                        if range_ok(dst, a) && scalar_ok(dst, s) {
                            return Some(Op::VecBinS {
                                op: kind,
                                count,
                                dst,
                                a,
                                s,
                            });
                        }
                    }
                }
                // Non-commutative `Sub`/`Div` with the shared scalar on the left still pack:
                // `s - x` is `VecBinS::SubR { a: x, s }` and `s / x` is `DivR`.
                let reversed = match kind {
                    VecBinOp::Sub => Some(VecBinOp::SubR),
                    VecBinOp::Div => Some(VecBinOp::DivR),
                    _ => None,
                };
                if let (Some(op), Some(x), Some(s)) = (
                    reversed,
                    b_seq,
                    is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2)),
                ) {
                    if range_ok(dst, x) && scalar_ok(dst, s) {
                        return Some(Op::VecBinS {
                            op,
                            count,
                            dst,
                            a: x,
                            s,
                        });
                    }
                }
                return None;
            }
            if let Some((kind, _, _)) = un_parts(run[0]) {
                let dst = is_seq(&|op| un_parts(op).filter(|p| p.0 == kind).map(|p| p.1))?;
                let src = is_seq(&|op| un_parts(op).filter(|p| p.0 == kind).map(|p| p.2))?;
                return range_ok(dst, src).then_some(Op::VecUn {
                    op: kind,
                    count,
                    dst,
                    src,
                });
            }
            None
        }
    }
}

/// Coalesces a `MulAdd`/`MaskedMulAdd` run into `VecFmaddS`/`VecMaskedFmaddS` when one factor is
/// a contiguous range and the other is one shared scalar.
fn vectorize_fmadd(run: &[Op], count: u8, n: u16, masked: bool) -> Option<Op> {
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0 + n <= d0;
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } if !masked => Some((dst, a, b, c)),
            Op::MaskedMulAdd { dst, a, b, c } if masked => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let same = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        if run[1..].iter().all(|&op| parts(op).map(get) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };
    let dst = seq(&|p| p.0)?;
    let c = seq(&|p| p.3)?;
    if !range_ok(dst, c) {
        return None;
    }
    let (a, s) = match (seq(&|p| p.1), same(&|p| p.2)) {
        (Some(a), Some(s)) => (a, s),
        _ => (seq(&|p| p.2)?, same(&|p| p.1)?),
    };
    if !range_ok(dst, a) || !scalar_ok(dst, s) {
        return None;
    }
    Some(if masked {
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        }
    } else {
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        }
    })
}

/// Coalesces a `MulAdd` run whose two factors are both contiguous ranges into `VecFmadd`.
fn vectorize_fmadd_vec(run: &[Op], count: u8, n: u16) -> Option<Op> {
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let dst = seq(&|p| p.0)?;
    let a = seq(&|p| p.1)?;
    let b = seq(&|p| p.2)?;
    let c = seq(&|p| p.3)?;
    if !range_ok(dst, a) || !range_ok(dst, b) || !range_ok(dst, c) {
        return None;
    }
    Some(Op::VecFmadd {
        count,
        dst,
        a,
        b,
        c,
    })
}

/// Coalesces a `MulAdd` run `dst_k = a_k * s + c` with one shared factor and one shared addend
/// into `VecBinS{Mul}` + `VecBinS{Add}`: the VM's `VecFmaddS` reads a contiguous addend range,
/// not a splat, so a shared `c` needs the two-op form. Both ops write `dst`, so no register grows.
fn vectorize_shared_mul_add(run: &[Op], count: u8, n: u16) -> Option<[Op; 2]> {
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let same = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        if run[1..].iter().all(|&op| parts(op).map(get) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };
    let dst = seq(&|p| p.0)?;
    let c = same(&|p| p.3)?;
    if !scalar_ok(dst, c) {
        return None;
    }
    if let (Some(a), Some(b)) = (seq(&|p| p.1), seq(&|p| p.2)) {
        if count < 3 || !range_ok(dst, a) || !range_ok(dst, b) {
            return None;
        }
        return Some([
            Op::VecBin {
                op: VecBinOp::Mul,
                count,
                dst,
                a,
                b,
            },
            Op::VecBinS {
                op: VecBinOp::Add,
                count,
                dst,
                a: dst,
                s: c,
            },
        ]);
    }
    let (a, s) = match (seq(&|p| p.1), same(&|p| p.2)) {
        (Some(a), Some(s)) => (a, s),
        _ => (seq(&|p| p.2)?, same(&|p| p.1)?),
    };
    if !range_ok(dst, a) || !scalar_ok(dst, s) {
        return None;
    }
    Some([
        Op::VecBinS {
            op: VecBinOp::Mul,
            count,
            dst,
            a,
            s,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count,
            dst,
            a: dst,
            s: c,
        },
    ])
}

fn ranges_overlap(a: u16, b: u16, n: u16) -> bool {
    let (a, b, n) = (u32::from(a), u32::from(b), u32::from(n));
    a < b + n && b < a + n
}

/// True when no op after `from` in its straight-line block reads a lane of `base..base + count`
/// before that lane is written again, so the value left in the range is never observed. A read
/// the scan cannot rule out inside the block, or a range still unresolved `MAX_LOCAL_SCAN` ops
/// later, is a no.
fn value_dead_after(ops: &[Op], blocks: &[u32], base: u16, count: u16, from: usize) -> bool {
    let Some(&block) = blocks.get(from) else {
        return false;
    };
    let end = u32::from(base) + u32::from(count);
    let full = if count >= 32 {
        u32::MAX
    } else {
        (1u32 << count) - 1
    };
    let stop = (from + 1 + MAX_LOCAL_SCAN).min(ops.len());
    let mut dead = 0u32;
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for (k, op) in ops.iter().enumerate().take(stop).skip(from + 1) {
        if blocks[k] != block {
            return false;
        }
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            if u32::from(r) >= u32::from(base)
                && u32::from(r) < end
                && dead & (1 << (r - base)) == 0
            {
                return false;
            }
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if u32::from(r) >= u32::from(base) && u32::from(r) < end {
                dead |= 1 << (r - base);
            }
        }
        if dead & full == full {
            return true;
        }
    }
    stop == ops.len()
}

/// Fuses `tmp = a * s` followed by `dst = tmp - c` into `VecFmsubS`, which computes exactly
/// `a * s - c`.
fn try_fuse_fmsub(first: Op, second: Op) -> Option<Op> {
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        a,
        s,
    } = first
    else {
        return None;
    };
    let Op::VecBin {
        op: VecBinOp::Sub,
        count: count2,
        dst,
        a: tmp2,
        b: c,
    } = second
    else {
        return None;
    };
    let n = u16::from(count);
    if count != count2 || tmp != tmp2 || ranges_overlap(c, tmp, n) {
        return None;
    }
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    if !range_ok(dst, a) || !range_ok(dst, c) {
        return None;
    }
    Some(Op::VecFmsubS {
        count,
        dst,
        a,
        s,
        c,
    })
}

/// Fuses `tmp = a * s` followed by `dst = x - tmp`. `VecFmsubS` computes `a * s - c`, so the
/// reversed subtract needs `VecFmaddS` over `-s`: `a * -s + x`. Negation is exact and IEEE
/// subtraction is addition of the negated operand, so that is bit-identical to `x - a * s`.
fn try_fuse_fmadd_rev(first: Op, second: Op) -> Option<Op> {
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        a,
        s,
    } = first
    else {
        return None;
    };
    let Op::VecBin {
        op: VecBinOp::Sub,
        count: count2,
        dst,
        a: x,
        b: tmp2,
    } = second
    else {
        return None;
    };
    let n = u16::from(count);
    if count != count2 || tmp != tmp2 {
        return None;
    }
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    if !range_ok(dst, a) || !range_ok(dst, x) {
        return None;
    }
    Some(Op::VecFmaddS {
        count,
        dst,
        a,
        s,
        c: x,
    })
}

/// One `VecBinS` multiply and the later subtract it fuses into, with the operand order that
/// decides whether the fused op needs the negated scalar.
struct FmsubSite {
    at: usize,
    partner: usize,
    count: u8,
    dst: u16,
    a: u16,
    s: u16,
    /// The subtrahend of `VecFmsubS` (`c`), or the minuend of `VecFmaddS` (`x`).
    other: u16,
    /// Set for the reversed `x - a * s` form, which is `VecFmaddS` over `-s`.
    reversed: bool,
}

impl FmsubSite {
    fn fused(&self, s: u16) -> Op {
        let (count, dst, a, c) = (self.count, self.dst, self.a, self.other);
        if self.reversed {
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            }
        } else {
            Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
            }
        }
    }
}

/// The later subtract that a `VecBinS` multiply at `i` can fuse with, when both sit in one
/// straight-line block, nothing between them touches the product or the multiply inputs, and the
/// product is dead after the subtract.
fn fmsub_partner(ops: &[Op], blocks: &[u32], reads: &[u32], i: usize) -> Option<FmsubSite> {
    let first = *ops.get(i)?;
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        ..
    } = first
    else {
        return None;
    };
    let n = u16::from(count);
    let block = blocks.get(i).copied()?;
    let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
    for j in i + 1..stop {
        if blocks.get(j).copied() != Some(block) {
            break;
        }
        let Op::VecBin {
            op: VecBinOp::Sub,
            count: count2,
            a: lhs,
            b: rhs,
            ..
        } = ops[j]
        else {
            continue;
        };
        if count != count2 {
            continue;
        }
        let fused = if lhs == tmp {
            // `dst = tmp - rhs`
            try_fuse_fmsub(first, ops[j])
        } else if rhs == tmp {
            // `dst = lhs - tmp`
            try_fuse_fmadd_rev(first, ops[j])
        } else {
            None
        };
        let Some(fused) = fused else { continue };
        let (count, dst, a, s, other, reversed) = match fused {
            Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
            } => (count, dst, a, s, c, false),
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            } => (count, dst, a, s, c, true),
            _ => continue,
        };
        // The fused op reads `a` and `s` at the subtract, so neither may change in between; the
        // other subtract operand is read at the same index in both forms.
        let clobbered = (i + 1..j).any(|k| {
            op_writes_range(&ops[k], a, n)
                || op_writes_reg(&ops[k], s)
                || op_reads_range(&ops[k], tmp, n)
                || op_writes_range(&ops[k], tmp, n)
        });
        if clobbered {
            continue;
        }
        // A whole-program read count of one per lane proves the product dead everywhere; the
        // block scan catches temps whose registers are reused later in a long straight line.
        let unread = (0..n).all(|k| reads.get((tmp + k) as usize).copied().unwrap_or(0) == 1);
        if dst != tmp && !unread && !value_dead_after(ops, blocks, tmp, n, j) {
            continue;
        }
        return Some(FmsubSite {
            at: i,
            partner: j,
            count,
            dst,
            a,
            s,
            other,
            reversed,
        });
    }
    None
}

/// A register holding `-value(s)` for a draw-invariant scalar, created once per compile. A
/// constant becomes a second `const_inits` entry; a uniform is negated once in `setup_ops`.
fn negate_scalar(shader: &mut CompiledShader, s: u16) -> Option<u16> {
    if let Some(&(_, v)) = shader.const_inits.iter().find(|&&(r, _)| r == s) {
        let value = -v;
        if let Some(&(r, _)) = shader
            .const_inits
            .iter()
            .find(|&&(_, w)| w.to_bits() == value.to_bits())
        {
            return Some(r);
        }
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.const_inits.push((r, value));
        return Some(r);
    }
    if shader.uniform_inits.iter().any(|&(r, _)| r == s) {
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.setup_ops.push(Op::Neg { dst: r, src: s });
        return Some(r);
    }
    // A draw-level setup output is invariant when the body never rewrites it.
    if shader.setup_ops.iter().any(|op| op.writes_reg(s))
        && !shader.ops.iter().any(|op| op.writes_reg(s))
    {
        if let Some(&Op::Neg { dst, .. }) = shader
            .setup_ops
            .iter()
            .find(|op| matches!(op, Op::Neg { src, .. } if *src == s))
        {
            return Some(dst);
        }
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.setup_ops.push(Op::Neg { dst: r, src: s });
        return Some(r);
    }
    None
}

/// Fuses `VecBinS` multiplies with a later subtract and the other multiply-add lowerings.
#[inline(never)]
fn fuse_vec_fmsub(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let mut scaled = false;
    let mut subtracted = false;
    let mut scalar_sub = false;
    let mut prev_mul = false;
    for op in &shader.ops {
        match op {
            Op::VecBinS {
                op: VecBinOp::Mul, ..
            } => {
                scaled = true;
                prev_mul = false;
            }
            Op::VecBin {
                op: VecBinOp::Sub, ..
            } => {
                subtracted = true;
                prev_mul = false;
            }
            Op::Mul { .. } => prev_mul = true,
            Op::Sub { .. } => {
                scalar_sub |= prev_mul;
                prev_mul = false;
            }
            _ => prev_mul = false,
        }
    }
    if scaled && subtracted {
        fuse_vec_fmsub_sites(shader);
    }
    if scalar_sub {
        fuse_scalar_fmsub_sites(shader);
    }
    if shader.ops.iter().any(|op| matches!(op, Op::Neg { .. })) {
        fuse_neg_uses(shader);
    }
}

/// Fuses a `VecBinS` multiply with a later subtract in the same block, dropping the multiply and
/// writing the result where the subtract was.
#[inline(never)]
fn fuse_vec_fmsub_sites(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let mut scaled = false;
    let mut subtracted = false;
    for op in &shader.ops {
        match op {
            Op::VecBinS {
                op: VecBinOp::Mul, ..
            } => scaled = true,
            Op::VecBin {
                op: VecBinOp::Sub, ..
            } => subtracted = true,
            _ => {}
        }
        if scaled && subtracted {
            break;
        }
    }
    if !scaled || !subtracted {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let reads = count_reads(&shader.ops, shader.num_regs);
    let mut sites: Vec<FmsubSite> = Vec::new();
    let mut i = 0;
    while i < shader.ops.len() {
        match fmsub_partner(&shader.ops, &blocks, &reads, i) {
            Some(site) => {
                i = site.partner + 1;
                sites.push(site);
            }
            None => i += 1,
        }
    }
    if sites.is_empty() {
        return;
    }
    // A reversed site needs `-s`; build one per distinct scalar and drop the sites whose scalar
    // is not a draw invariant.
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut keep = vec![true; sites.len()];
    for (k, site) in sites.iter().enumerate() {
        if !site.reversed {
            continue;
        }
        if negated.iter().any(|&(from, _)| from == site.s) {
            continue;
        }
        match negate_scalar(shader, site.s) {
            Some(to) => negated.push((site.s, to)),
            None => keep[k] = false,
        }
    }
    let negated_of = |s: u16| {
        negated
            .iter()
            .find(|&&(from, _)| from == s)
            .map(|&(_, to)| to)
    };
    let mut out = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut next = 0usize;
    let mut i = 0;
    while i < shader.ops.len() {
        remap[i] = out.len() as u32;
        if let Some(site) = sites.get(next).filter(|site| site.at == i && keep[next]) {
            let j = site.partner;
            let base = out.len() as u32;
            for (offset, slot) in remap[i + 1..=j].iter_mut().enumerate() {
                *slot = base + offset as u32;
            }
            out.extend_from_slice(&shader.ops[i + 1..j]);
            let s = negated_of(site.s).unwrap_or(site.s);
            out.push(site.fused(s));
            next += 1;
            i = j + 1;
            continue;
        }
        if sites.get(next).is_some_and(|site| site.at == i) {
            next += 1;
        }
        out.push(shader.ops[i]);
        i += 1;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
}

#[derive(Clone, Copy)]
enum NegUseKind {
    Add,
    Sub,
    Mul,
    Div,
}

struct NegUse {
    at: usize,
    dst: u16,
    kind: NegUseKind,
    other: u16,
}

struct NegPlan {
    neg_at: usize,
    src: u16,
    uses: Vec<NegUse>,
}

/// Folds a scalar `Neg` into every local use that can absorb it: `x + (-s)` becomes `x - s`,
/// `x - (-s)` becomes `x + s`, `(-s) * c` becomes `s * (-c)` and `c / (-s)` becomes `(-c) / s`.
#[inline(never)]
fn fuse_neg_uses(shader: &mut CompiledShader) {
    let has_adjacent_use = shader.ops.windows(2).any(|w| match (w[0], w[1]) {
        (
            Op::Neg { dst, .. },
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. },
        ) => a == dst || b == dst,
        _ => false,
    });
    if !has_adjacent_use {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let targets = collect_jump_targets(&shader.ops);
    let mut plans: Vec<NegPlan> = Vec::new();
    let mut claimed = vec![false; shader.ops.len()];
    let mut reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        let Op::Neg { dst: t, src: s } = *op else {
            continue;
        };
        if t == s || targets[i] {
            continue;
        }
        let block = blocks[i];
        let mut uses: Vec<NegUse> = Vec::new();
        let mut ok = true;
        let mut src_written = false;
        let mut last_use = i;
        for (k, op) in shader.ops.iter().enumerate().skip(i + 1) {
            if blocks[k] != block {
                break;
            }
            if targets[k] {
                ok = false;
                break;
            }
            reads.clear();
            op.collect_reads(&mut reads);
            let reads_t = reads.iter().filter(|&&r| r == t).count();
            if reads_t > 0 {
                if src_written || claimed[k] {
                    ok = false;
                    break;
                }
                let replacement = match *op {
                    Op::Add { dst, a, b } if a == t && b != t => Some((dst, NegUseKind::Add, b)),
                    Op::Add { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Add, a)),
                    Op::Sub { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Sub, a)),
                    Op::Mul { dst, a, b } if a == t && b != t => Some((dst, NegUseKind::Mul, b)),
                    Op::Mul { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Mul, a)),
                    Op::Div { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Div, a)),
                    _ => None,
                };
                let Some((dst, kind, other)) = replacement else {
                    ok = false;
                    break;
                };
                if reads_t != 1 {
                    ok = false;
                    break;
                }
                uses.push(NegUse {
                    at: k,
                    dst,
                    kind,
                    other,
                });
                last_use = k;
            }
            if op.writes_reg(s) {
                src_written = true;
            }
            if op.writes_reg(t) || op.is_control() {
                break;
            }
        }
        if !ok || uses.is_empty() {
            continue;
        }
        if !temp_dead_after_control(&shader.ops, t, 1, last_use, 0) {
            continue;
        }
        for use_op in &uses {
            claimed[use_op.at] = true;
        }
        plans.push(NegPlan {
            neg_at: i,
            src: s,
            uses,
        });
    }
    if plans.is_empty() {
        return;
    }
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut replacements: Vec<(usize, Op)> = Vec::new();
    let mut removed = vec![false; shader.ops.len()];
    for plan in plans {
        let mut rewritten = Vec::with_capacity(plan.uses.len());
        let mut ok = true;
        for use_op in &plan.uses {
            let op = match use_op.kind {
                NegUseKind::Add => Op::Sub {
                    dst: use_op.dst,
                    a: use_op.other,
                    b: plan.src,
                },
                NegUseKind::Sub => Op::Add {
                    dst: use_op.dst,
                    a: use_op.other,
                    b: plan.src,
                },
                NegUseKind::Mul => {
                    let Some(neg_other) = cached_negate(shader, use_op.other, &mut negated) else {
                        ok = false;
                        break;
                    };
                    Op::Mul {
                        dst: use_op.dst,
                        a: plan.src,
                        b: neg_other,
                    }
                }
                NegUseKind::Div => {
                    let Some(neg_other) = cached_negate(shader, use_op.other, &mut negated) else {
                        ok = false;
                        break;
                    };
                    Op::Div {
                        dst: use_op.dst,
                        a: neg_other,
                        b: plan.src,
                    }
                }
            };
            rewritten.push((use_op.at, op));
        }
        if !ok {
            continue;
        }
        removed[plan.neg_at] = true;
        replacements.extend(rewritten);
    }
    if !removed.iter().any(|&r| r) {
        return;
    }
    let mut ops = std::mem::take(&mut shader.ops);
    for (at, op) in replacements {
        ops[at] = op;
    }
    let keep: Vec<bool> = removed.iter().map(|&r| !r).collect();
    shader.ops = retain_ops(ops, &keep);
}

/// One negated scalar per pass, so a shared factor adds one setup op or constant.
fn cached_negate(shader: &mut CompiledShader, s: u16, cache: &mut Vec<(u16, u16)>) -> Option<u16> {
    if let Some(&(_, to)) = cache.iter().find(|&&(from, _)| from == s) {
        return Some(to);
    }
    let to = negate_scalar(shader, s)?;
    cache.push((s, to));
    Some(to)
}

enum ScalarFmsubKind {
    SubTmpFrom { x: u16 },
    TmpMinus { y: u16 },
}

struct RawScalarFmsub {
    at: usize,
    dst: u16,
    a: u16,
    b: u16,
    kind: ScalarFmsubKind,
}

fn scalar_fmsub_at(
    ops: &[Op],
    blocks: &[u32],
    reads: &[u32],
    targets: &[bool],
    i: usize,
) -> Option<RawScalarFmsub> {
    if i + 1 >= ops.len() || targets[i + 1] || blocks[i] != blocks[i + 1] {
        return None;
    }
    let Op::Mul { dst: tmp, a, b } = ops[i] else {
        return None;
    };
    let Op::Sub { dst, a: x, b: y } = ops[i + 1] else {
        return None;
    };
    if dst != tmp {
        let unread = reads.get(tmp as usize).copied().unwrap_or(0) == 1;
        if !unread && !value_dead_after(ops, blocks, tmp, 1, i + 1) {
            return None;
        }
    }
    if y == tmp && x != tmp {
        return Some(RawScalarFmsub {
            at: i,
            dst,
            a,
            b,
            kind: ScalarFmsubKind::SubTmpFrom { x },
        });
    }
    if x == tmp && y != tmp {
        return Some(RawScalarFmsub {
            at: i,
            dst,
            a,
            b,
            kind: ScalarFmsubKind::TmpMinus { y },
        });
    }
    None
}

/// Fuses adjacent scalar `Mul` + `Sub` into one `MulAdd` when one operand can be negated at
/// draw level: `x - a*b` becomes `a*(-b) + x` and `a*b - y` becomes `a*b + (-y)`.
#[inline(never)]
fn fuse_scalar_fmsub_sites(shader: &mut CompiledShader) {
    if !shader
        .ops
        .windows(2)
        .any(|w| matches!((w[0], w[1]), (Op::Mul { .. }, Op::Sub { .. })))
    {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let reads = count_reads(&shader.ops, shader.num_regs);
    let targets = collect_jump_targets(&shader.ops);
    // The smoothstep lowering has a `Mul`+`Sub` tail that its own pass folds; leave it intact.
    let mut in_smoothstep = Vec::new();
    if has_smoothstep_candidate(&shader.ops) {
        let mut written = vec![false; shader.num_regs];
        for op in &shader.ops {
            mark_writes(op, &mut written, true);
        }
        in_smoothstep.resize(shader.ops.len(), false);
        let mut k = 0;
        while k < shader.ops.len() {
            if let Some((_, len)) =
                match_smoothstep(&shader.ops, &targets, &written, &shader.const_inits, k)
            {
                for slot in &mut in_smoothstep[k..k + len] {
                    *slot = true;
                }
                k += len;
            } else {
                k += 1;
            }
        }
    }
    let mut raws = Vec::new();
    let mut i = 0;
    while i + 1 < shader.ops.len() {
        if in_smoothstep.get(i).copied().unwrap_or(false)
            || in_smoothstep.get(i + 1).copied().unwrap_or(false)
        {
            i += 1;
            continue;
        }
        match scalar_fmsub_at(&shader.ops, &blocks, &reads, &targets, i) {
            Some(site) => {
                raws.push(site);
                i += 2;
            }
            None => i += 1,
        }
    }
    if raws.is_empty() {
        return;
    }
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut replacements: Vec<(usize, Op)> = Vec::with_capacity(raws.len());
    for raw in raws {
        let op = match raw.kind {
            ScalarFmsubKind::SubTmpFrom { x } => {
                if let Some(nb) = cached_negate(shader, raw.b, &mut negated) {
                    Op::MulAdd {
                        dst: raw.dst,
                        a: raw.a,
                        b: nb,
                        c: x,
                    }
                } else if let Some(na) = cached_negate(shader, raw.a, &mut negated) {
                    Op::MulAdd {
                        dst: raw.dst,
                        a: na,
                        b: raw.b,
                        c: x,
                    }
                } else {
                    continue;
                }
            }
            ScalarFmsubKind::TmpMinus { y } => {
                let Some(ny) = cached_negate(shader, y, &mut negated) else {
                    continue;
                };
                Op::MulAdd {
                    dst: raw.dst,
                    a: raw.a,
                    b: raw.b,
                    c: ny,
                }
            }
        };
        replacements.push((raw.at, op));
    }
    if replacements.is_empty() {
        return;
    }
    let ops = std::mem::take(&mut shader.ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut next = 0;
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some(&(at, op)) = replacements.get(next).filter(|&&(at, _)| at == i) {
            debug_assert_eq!(at, i);
            remap[i + 1] = out.len() as u32;
            out.push(op);
            next += 1;
            i += 2;
            continue;
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
}

/// The vector opcode a scalar op coalesces into, so clustering only groups like with like.
#[derive(Clone, Copy, PartialEq, Eq)]
enum VectorKey {
    Mov,
    MaskedMov,
    Select,
    MulAdd,
    MaskedMulAdd,
    Bin(VecBinOp),
    Un(VecUnOp),
}

fn vector_key(op: &Op) -> Option<VectorKey> {
    match *op {
        Op::Mov { .. } => Some(VectorKey::Mov),
        Op::MaskedMov { .. } => Some(VectorKey::MaskedMov),
        Op::Select { .. } => Some(VectorKey::Select),
        Op::MulAdd { .. } => Some(VectorKey::MulAdd),
        Op::MaskedMulAdd { .. } => Some(VectorKey::MaskedMulAdd),
        _ => {
            if let Some((kind, _, _, _)) = bin_parts(*op) {
                return Some(VectorKey::Bin(kind));
            }
            un_parts(*op).map(|(kind, _, _)| VectorKey::Un(kind))
        }
    }
}

fn vector_dst(op: &Op) -> Option<u16> {
    match *op {
        Op::Mov { dst, .. }
        | Op::MaskedMov { dst, .. }
        | Op::Select { dst, .. }
        | Op::MulAdd { dst, .. }
        | Op::MaskedMulAdd { dst, .. } => Some(dst),
        _ => bin_parts(*op)
            .map(|p| p.1)
            .or_else(|| un_parts(*op).map(|p| p.1)),
    }
}

/// Ops a reordering must not cross: control flow, masked regions, memory, samples, and
/// derivatives, whose results depend on the lanes and positions around them.
fn is_reorder_barrier(op: &Op) -> bool {
    op.is_control()
        || op.is_sampler()
        || matches!(
            op,
            Op::Discard
                | Op::StoreOutput { .. }
                | Op::StoreRegIndexed { .. }
                | Op::LoadRegIndexed { .. }
                | Op::DfDx { .. }
                | Op::DfDy { .. }
                | Op::Fwidth { .. }
        )
}

/// True when moving `ops[from]` to `to` (which shifts `to..from` right) has no read/write
/// conflict with any op it crosses.
fn can_move_before(ops: &[Op], from: usize, to: usize) -> bool {
    let mut reads = SmallRegs::new();
    let mut writes = SmallRegs::new();
    reads.collect_from(&ops[from], false);
    writes.collect_from(&ops[from], true);
    for op in &ops[to..from] {
        if reads.iter().any(|r| op.writes_reg(r)) {
            return false;
        }
        if writes.iter().any(|r| op.reads_reg(r)) {
            return false;
        }
        if writes.iter().any(|r| op.writes_reg(r)) {
            return false;
        }
    }
    true
}

/// Up to four registers on the stack, spilling only for an unusually wide op.
struct SmallRegs {
    inline: [u16; 4],
    len: usize,
    spill: Vec<u16>,
}

impl SmallRegs {
    fn new() -> Self {
        Self {
            inline: [0; 4],
            len: 0,
            spill: Vec::new(),
        }
    }

    fn push(&mut self, r: u16) {
        if self.len < self.inline.len() {
            self.inline[self.len] = r;
        } else {
            self.spill.push(r);
        }
        self.len += 1;
    }

    fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        self.inline[..self.len.min(self.inline.len())]
            .iter()
            .copied()
            .chain(self.spill.iter().copied())
    }

    fn collect_from(&mut self, op: &Op, writes: bool) {
        macro_rules! one {
            ($r:expr) => {
                self.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    self.push($b.wrapping_add(k as u16));
                }
            };
        }
        if writes {
            op_writes!(op, one, range);
        } else {
            op_reads!(op, one, range);
        }
    }
}

/// Moves compatible scalar ops next to each other inside `lo..hi` so `vectorize_runs` can pack
/// them. Each candidate is only moved past ops with no dependency, and only when the resulting
/// run actually coalesces into a form `accept` admits.
fn cluster_block(ops: &mut [Op], lo: usize, hi: usize, window: usize, accept: fn(&Op) -> bool) {
    let mut i = lo;
    while i < hi {
        let (Some(key), Some(base)) = (vector_key(&ops[i]), vector_dst(&ops[i])) else {
            i += 1;
            continue;
        };
        let mut end = i + 1;
        while end < hi && end - i < 4 {
            let expected = base.wrapping_add((end - i) as u16);
            let limit = (end + window).min(hi);
            let mut next = None;
            for j in end..limit {
                if vector_key(&ops[j]) != Some(key) || vector_dst(&ops[j]) != Some(expected) {
                    continue;
                }
                if !can_move_before(ops, j, end) {
                    continue;
                }
                ops[end..=j].rotate_right(1);
                let width = end + 1 - i;
                if try_vectorize(&ops[i..end + 1]).is_some_and(|op| accept(&op))
                    || vectorize_shared_mul_add(&ops[i..end + 1], width as u8, width as u16)
                        .is_some_and(|[first, second]| accept(&first) && accept(&second))
                {
                    next = Some(end + 1);
                    break;
                }
                ops[end..=j].rotate_left(1);
            }
            match next {
                Some(advanced) => end = advanced,
                None => break,
            }
        }
        i = end.max(i + 1);
    }
}

/// Reorders same-opcode scalar ops with consecutive destinations within each straight-line block,
/// so the vector pass sees runs the frontend interleaved with other lanes' work.
#[cfg(test)]
#[inline(never)]
fn cluster_for_vectorization(ops: &[Op]) -> Vec<Op> {
    cluster_for_vectorization_owned(ops.to_vec())
}

#[inline(never)]
fn cluster_for_vectorization_owned(ops: Vec<Op>) -> Vec<Op> {
    cluster_for_vectorization_filtered_owned(ops, |_| true)
}

#[inline(never)]
fn cluster_for_vectorization_filtered_owned(mut ops: Vec<Op>, accept: fn(&Op) -> bool) -> Vec<Op> {
    const WINDOW: usize = 24;
    let has_jumps = ops.iter().any(|op| op.jump_target().is_some());
    let targets = if has_jumps {
        collect_jump_targets(&ops)
    } else {
        Vec::new()
    };
    let mut start = 0usize;
    for i in 0..ops.len() {
        if has_jumps && targets[i] && i > start {
            cluster_block(&mut ops, start, i, WINDOW, accept);
            start = i;
        }
        if is_reorder_barrier(&ops[i]) {
            let end = i + 1;
            if end > start {
                cluster_block(&mut ops, start, end, WINDOW, accept);
            }
            start = end;
        }
    }
    if start < ops.len() {
        let end = ops.len();
        cluster_block(&mut ops, start, end, WINDOW, accept);
    }
    ops
}

/// Coalesces runs of 4, 3, or 2 consecutive vectorizable ops (with no jump into the middle).
#[cfg(test)]
#[inline(never)]
fn vectorize_runs(ops: &[Op]) -> Vec<Op> {
    vectorize_runs_owned(ops.to_vec())
}

#[inline(never)]
fn vectorize_runs_owned(ops: Vec<Op>) -> Vec<Op> {
    vectorize_runs_filtered_owned(ops, |_| true)
}

#[inline(never)]
fn vectorize_runs_filtered_owned(mut ops: Vec<Op>, accept: fn(&Op) -> bool) -> Vec<Op> {
    let len = ops.len();
    let has_jumps = ops.iter().any(|op| op.jump_target().is_some());
    let targets = if has_jumps {
        collect_jump_targets(&ops)
    } else {
        Vec::new()
    };
    let mut remap = if has_jumps {
        vec![0u32; len + 1]
    } else {
        Vec::new()
    };
    let mut j = 0;
    let mut out = 0usize;
    while j < len {
        if has_jumps {
            remap[j] = out as u32;
        }
        let mut matched: Option<(usize, Op, Option<Op>)> = None;
        for width in [4usize, 3, 2] {
            let end = j + width;
            if end <= len && (!has_jumps || !targets[j + 1..end].contains(&true)) {
                if let Some(fused) = try_vectorize(&ops[j..end]).filter(|op| accept(op)) {
                    matched = Some((end, fused, None));
                    break;
                }
                if let Some([first, second]) =
                    vectorize_shared_mul_add(&ops[j..end], width as u8, width as u16)
                        .filter(|[first, second]| accept(first) && accept(second))
                {
                    matched = Some((end, first, Some(second)));
                    break;
                }
            }
        }
        if let Some((end, first, second)) = matched {
            if has_jumps {
                for slot in &mut remap[j + 1..end] {
                    *slot = out as u32;
                }
            }
            ops[out] = first;
            out += 1;
            if let Some(second) = second {
                ops[out] = second;
                out += 1;
            }
            j = end;
        } else {
            let op = ops[j];
            ops[out] = op;
            out += 1;
            j += 1;
        }
    }
    ops.truncate(out);
    if has_jumps {
        remap[len] = out as u32;
        remap_targets(&mut ops, &remap);
    }
    ops
}

/// Vector forms the packed VM, tape, and vertex fast plan all evaluate: setup ops may be inlined
/// into a micro tape, whose encoder rejects other vector shapes and would drop the tape.
fn setup_vector_ok(op: &Op) -> bool {
    match *op {
        Op::VecMov { .. } | Op::VecFmadd { .. } | Op::VecFmaddS { .. } => true,
        Op::VecBin { op, .. } => matches!(op, VecBinOp::Add | VecBinOp::Sub | VecBinOp::Mul),
        Op::VecBinS { op, .. } => {
            matches!(
                op,
                VecBinOp::Add | VecBinOp::Sub | VecBinOp::SubR | VecBinOp::Mul
            )
        }
        _ => false,
    }
}

/// Packs runs of uniform-only scalar setup ops into the vector forms the tape encodes, so a
/// draw-level uniform expression like `u_color * u_opacity` runs as one vector multiply per batch
/// instead of one op per lane.
#[inline(never)]
fn vectorize_setup_ops(shader: &mut CompiledShader) {
    if shader.setup_ops.len() < 2 {
        return;
    }
    let ops = std::mem::take(&mut shader.setup_ops);
    let clustered = cluster_for_vectorization_filtered_owned(ops, setup_vector_ok);
    shader.setup_ops = vectorize_runs_filtered_owned(clustered, setup_vector_ok);
}

/// True when lane `k` of the chain multiplies the same two contiguous vec3 ranges as `Dot3`
/// would; multiplication commutes, so either factor order is accepted per lane.
fn dot_lane(a0: u16, b0: u16, k: u16, a: u16, b: u16) -> bool {
    (a == a0.wrapping_add(k) && b == b0.wrapping_add(k))
        || (a == b0.wrapping_add(k) && b == a0.wrapping_add(k))
}

/// Fuses `Mul(a0, b0)` + `MulAdd(a1, b1, d0)` + `MulAdd(a2, b2, d1)` into one `Dot3` when the
/// factors walk two contiguous vec3 ranges and both partial sums are dead after the chain.
fn try_fuse_dot3(first: Op, second: Op, third: Op, use_count: &[u32]) -> Option<Op> {
    let Op::Mul {
        dst: d0,
        a: a0,
        b: b0,
    } = first
    else {
        return None;
    };
    let (d1, a1, b1, c1) = match second {
        Op::MulAdd { dst, a, b, c } => (dst, a, b, c),
        _ => return None,
    };
    let (d2, a2, b2, c2) = match third {
        Op::MulAdd { dst, a, b, c } => (dst, a, b, c),
        _ => return None,
    };
    if c1 != d0 || c2 != d1 || d0 == d1 || d2 == d0 || d2 == d1 {
        return None;
    }
    if !dot_lane(a0, b0, 1, a1, b1) || !dot_lane(a0, b0, 2, a2, b2) {
        return None;
    }
    // Each partial sum is read only by the next link; any other read keeps the chain scalar.
    if use_count.get(d0 as usize).copied().unwrap_or(0) != 1
        || use_count.get(d1 as usize).copied().unwrap_or(0) != 1
    {
        return None;
    }
    // `Dot3` reads all six factors before writing `dst`, so a range that names a partial sum
    // would read the value the scalar chain had already overwritten.
    let overlaps = |r: u16| r >= a0 && r < a0.wrapping_add(3) || r >= b0 && r < b0.wrapping_add(3);
    if overlaps(d0) || overlaps(d1) {
        return None;
    }
    Some(Op::Dot3 {
        dst: d2,
        a: a0,
        b: b0,
    })
}

/// Fuses `MulAdd(a0, b0, c0)` + `MulAdd(a1, b1, d0)` + `MulAdd(a2, b2, d1)` over two contiguous
/// vec3 ranges into `Dot3` plus one `Add` for the initial addend.
fn try_fuse_dot3_add(first: Op, second: Op, third: Op, use_count: &[u32]) -> Option<[Op; 2]> {
    let Op::MulAdd {
        dst: d0,
        a: a0,
        b: b0,
        c: c0,
    } = first
    else {
        return None;
    };
    let Op::MulAdd {
        dst: d1,
        a: a1,
        b: b1,
        c: c1,
    } = second
    else {
        return None;
    };
    let Op::MulAdd {
        dst: d2,
        a: a2,
        b: b2,
        c: c2,
    } = third
    else {
        return None;
    };
    if c1 != d0 || c2 != d1 || d0 == d1 || d2 == c0 {
        return None;
    }
    if !dot_lane(a0, b0, 1, a1, b1) || !dot_lane(a0, b0, 2, a2, b2) {
        return None;
    }
    if use_count.get(d0 as usize).copied().unwrap_or(0) != 1
        || use_count.get(d1 as usize).copied().unwrap_or(0) != 1
    {
        return None;
    }
    let overlaps = |r: u16| r >= a0 && r < a0.wrapping_add(3) || r >= b0 && r < b0.wrapping_add(3);
    if overlaps(d0) || overlaps(d1) {
        return None;
    }
    Some([
        Op::Dot3 {
            dst: d2,
            a: a0,
            b: b0,
        },
        Op::Add {
            dst: d2,
            a: d2,
            b: c0,
        },
    ])
}

/// Rewrites every adjacent `Mul`/`MulAdd`/`MulAdd` chain into one `Dot3`, retargeting jumps.
#[inline(never)]
fn fuse_dot3(ops: Vec<Op>, use_count: &[u32]) -> Vec<Op> {
    // A `Mul`+two-`MulAdd` or three-`MulAdd` window is the only shape that can fuse.
    let has_mul = ops.iter().any(|op| matches!(op, Op::Mul { .. }));
    let has_mul_add = ops.iter().any(|op| matches!(op, Op::MulAdd { .. }));
    let has_chain = ops.windows(3).any(|w| {
        matches!(
            (w[0], w[1], w[2]),
            (Op::MulAdd { .. }, Op::MulAdd { .. }, Op::MulAdd { .. })
        )
    });
    if !(has_mul && has_mul_add) && !has_chain {
        return ops;
    }
    let targets = collect_jump_targets(&ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if i + 2 < ops.len() && !targets[i + 1] && !targets[i + 2] {
            if let Some(fused) = try_fuse_dot3(ops[i], ops[i + 1], ops[i + 2], use_count) {
                remap[i + 1] = out.len() as u32;
                remap[i + 2] = out.len() as u32;
                out.push(fused);
                i += 3;
                continue;
            }
            if let Some([dot, add]) = try_fuse_dot3_add(ops[i], ops[i + 1], ops[i + 2], use_count) {
                remap[i + 1] = out.len() as u32;
                remap[i + 2] = out.len() as u32;
                out.push(dot);
                out.push(add);
                i += 3;
                continue;
            }
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Runs of consecutive registers that some op addresses as one range.
struct Groups {
    of: Vec<usize>,
    starts: Vec<usize>,
    n: usize,
}

impl Groups {
    fn new(shader: &CompiledShader, n: usize) -> Groups {
        // `linked[r]`: r and r + 1 belong to one contiguous operand range.
        let mut linked = vec![false; n];
        for op in shader.setup_ops.iter().chain(&shader.ops) {
            op.for_each_range(|base, len| {
                for r in base as usize..(base as usize).saturating_add(len).saturating_sub(1) {
                    if let Some(slot) = linked.get_mut(r) {
                        *slot = true;
                    }
                }
            });
        }
        let mut of = vec![0; n];
        let mut starts = Vec::new();
        for r in 0..n {
            if r == 0 || !linked[r - 1] {
                starts.push(r);
            }
            of[r] = starts.len() - 1;
        }
        Groups { of, starts, n }
    }

    fn len(&self) -> usize {
        self.starts.len()
    }

    fn size(&self, g: usize) -> usize {
        self.starts.get(g + 1).copied().unwrap_or(self.n) - self.starts[g]
    }

    fn assign(&self, g: usize, to: usize, map: &mut [u16]) {
        let start = self.starts[g];
        let size = self.size(g);
        let Some(slots) = map.get_mut(start..start + size) else {
            return;
        };
        for (k, slot) in slots.iter_mut().enumerate() {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = (to + k) as u16;
        }
    }
}

/// Groups shared between draw setup and the body must survive every invocation.
fn pinned_groups(shader: &CompiledShader, groups: &Groups) -> Vec<bool> {
    let mut pinned = vec![false; groups.len()];
    let mut setup = vec![false; groups.len()];
    let mut body = vec![false; groups.len()];
    let mut seen = vec![false; groups.n];
    let inits = shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r));
    for r in inits {
        setup[groups.of[r as usize]] = true;
        seen[r as usize] = true;
    }
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let g = groups.of[r as usize];
            setup[g] = true;
            if !seen[r as usize] {
                pinned[g] = true;
            }
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            setup[groups.of[r as usize]] = true;
            if op.writes_all_lanes() {
                seen[r as usize] = true;
            }
        }
    }
    for op in &shader.ops {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            body[groups.of[r as usize]] = true;
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            body[groups.of[r as usize]] = true;
        }
    }
    let control = shader.setup_ops.iter().any(Op::is_control);
    for g in 0..groups.len() {
        pinned[g] |= setup[g] && (body[g] || control);
    }
    pinned
}

#[derive(Clone, Copy)]
struct Interval {
    start: usize,
    end: usize,
    /// Every register of the group is first written in all lanes before any read.
    written_first: bool,
}

/// The first and last op that reads or writes each group. A masked write counts as a read,
/// since it keeps the inactive lanes.
fn live_intervals(ops: &[Op], groups: &Groups) -> Vec<Option<Interval>> {
    let mut intervals: Vec<Option<Interval>> = vec![None; groups.len()];
    let mut seen = vec![false; groups.n];
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let mut touch = |r: u16, full_write: bool| {
            let Some(&g) = groups.of.get(r as usize) else {
                return;
            };
            let first = match seen.get_mut(r as usize) {
                Some(slot) => !std::mem::replace(slot, true),
                None => false,
            };
            let iv = intervals[g].get_or_insert(Interval {
                start: i,
                end: i,
                written_first: true,
            });
            iv.end = i;
            if first && !full_write {
                iv.written_first = false;
            }
        };
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            touch(r, false);
        }
        writes.clear();
        op.collect_writes(&mut writes);
        let full = op.writes_all_lanes();
        for &r in &writes {
            touch(r, full);
        }
    }
    intervals
}

/// A value live across a loop's back edge must keep its register for the whole loop: one that
/// is live into or out of the loop, or read in an iteration before that iteration writes it.
fn extend_over_loops(ops: &[Op], intervals: &mut [Option<Interval>], pinned: &[bool]) {
    let mut loops: Vec<(usize, usize)> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| match *op {
            Op::LoopEnd { target } | Op::Jump { target } if (target as usize) <= i => {
                Some((target as usize, i))
            }
            _ => None,
        })
        .collect();
    // Innermost first, so an extension an inner loop forces is already in place when its enclosing
    // loop is checked and properly nested loops settle in one sweep.
    loops.sort_by_key(|&(start, _)| std::cmp::Reverse(start));
    let groups: Vec<usize> = (0..intervals.len())
        .filter(|&g| !pinned.get(g).copied().unwrap_or(false))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &(top, end) in &loops {
            for &g in &groups {
                let Some(iv) = intervals[g].as_mut() else {
                    continue;
                };
                if iv.end < top || iv.start > end {
                    continue;
                }
                let inside = iv.start >= top && iv.end <= end;
                if inside && iv.written_first {
                    continue;
                }
                if iv.start > top || iv.end < end {
                    iv.start = iv.start.min(top);
                    iv.end = iv.end.max(end);
                    changed = true;
                }
            }
        }
    }
}

/// The first `size` consecutive registers all free before op `start`. A register freed by op
/// `start` itself is not reused there, so no op reads and writes one shared register.
fn first_free_run(busy_until: &[usize], size: usize, start: usize) -> usize {
    let mut run = 0;
    for p in 0.. {
        let free = busy_until.get(p).is_none_or(|&end| end < start);
        run = if free { run + 1 } else { 0 };
        if run == size {
            return p + 1 - size;
        }
    }
    unreachable!("the run always fits past the end")
}

/// Renumbers registers so values whose live ranges do not overlap share one, shrinking the
/// register file (64 bytes per register) to fit the L1 cache. Contiguous operand ranges and
/// draw-level values keep dedicated, consecutive registers.
#[inline(never)]
fn allocate_registers(shader: &mut CompiledShader) {
    let n = shader.num_regs;
    if n == 0 {
        return;
    }
    let groups = Groups::new(shader, n);
    let mut intervals = live_intervals(&shader.ops, &groups);
    let mut pinned = pinned_groups(shader, &groups);
    // A body value read before its first write can survive from a previous draw.
    if !shader.setup_ops.is_empty() {
        for (g, iv) in intervals.iter().enumerate() {
            if iv.is_some_and(|iv| !iv.written_first) {
                pinned[g] = true;
            }
        }
    }
    extend_over_loops(&shader.ops, &mut intervals, &pinned);
    let (copies, loop_share) = copy_sources(shader, &groups, &pinned, &intervals);

    let mut map = vec![u16::MAX; n];
    let mut next = 0usize;
    for g in (0..groups.len()).filter(|&g| pinned[g]) {
        groups.assign(g, next, &mut map);
        next += groups.size(g);
    }
    let base = next;

    let mut setup_intervals = live_intervals(&shader.setup_ops, &groups);
    for iv in setup_intervals.iter_mut().flatten() {
        iv.start += 1;
        iv.end += 1;
    }
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        let g = groups.of[r as usize];
        let iv = setup_intervals[g].get_or_insert(Interval {
            start: 0,
            end: 0,
            written_first: true,
        });
        iv.start = 0;
    }
    let mut setup_order: Vec<usize> = (0..groups.len())
        .filter(|&g| !pinned[g] && setup_intervals[g].is_some())
        .collect();
    setup_order.sort_by_key(|&g| setup_intervals[g].map(|iv| iv.start));
    let mut setup_busy = Vec::new();
    for g in setup_order {
        let Some(iv) = setup_intervals[g] else {
            continue;
        };
        let size = groups.size(g);
        let at = first_free_run(&setup_busy, size, iv.start);
        if setup_busy.len() < at + size {
            setup_busy.resize(at + size, 0);
        }
        for slot in &mut setup_busy[at..at + size] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = iv.end;
        }
        groups.assign(g, base + at, &mut map);
    }

    let mut order: Vec<usize> = (0..groups.len())
        .filter(|&g| !pinned[g] && intervals[g].is_some())
        .collect();
    order.sort_by_key(|&g| intervals[g].map(|iv| iv.start));
    let mut busy_until: Vec<usize> = Vec::new();
    for g in order {
        let Some(iv) = intervals[g] else { continue };
        let size = groups.size(g);
        let reused = match copies[g] {
            Some(src) => coalesced_at(&busy_until, &map, base, src, size, iv.start),
            None => None,
        };
        let at = match reused {
            Some(at) => at,
            None => match copies[g] {
                Some(src) if loop_share[g] => {
                    match map
                        .get(src as usize)
                        .copied()
                        .filter(|&slot| slot != u16::MAX && slot as usize >= base)
                    {
                        Some(slot) => slot as usize - base,
                        None => first_free_run(&busy_until, size, iv.start),
                    }
                }
                _ => first_free_run(&busy_until, size, iv.start),
            },
        };
        if busy_until.len() < at + size {
            busy_until.resize(at + size, 0);
        }
        for slot in &mut busy_until[at..at + size] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = (*slot).max(iv.end);
        }
        groups.assign(g, base + at, &mut map);
    }

    let lookup = |r: u16| map.get(r as usize).copied().unwrap_or(r);
    for op in shader.setup_ops.iter_mut().chain(&mut shader.ops) {
        op.map_regs(lookup);
    }
    for (r, _) in &mut shader.const_inits {
        *r = lookup(*r);
    }
    for (r, _) in &mut shader.uniform_inits {
        *r = lookup(*r);
    }
    shader.num_regs = base + busy_until.len().max(setup_busy.len());
    shader.ops = drop_identity_moves(std::mem::take(&mut shader.ops));
}

/// For each unpinned copy group whose first live op is `Mov` (one register) or `VecMov` (2..=4
/// contiguous registers), the source base, when the source is another unpinned group of the same
/// size and a must-analysis proves the copy runs before every read of the destination.
fn copy_sources(
    shader: &CompiledShader,
    groups: &Groups,
    pinned: &[bool],
    intervals: &[Option<Interval>],
) -> (Vec<Option<u16>>, Vec<bool>) {
    let mut copies = vec![None; groups.len()];
    let mut candidate: Vec<Option<u32>> = vec![None; shader.num_regs];
    let mut bit_of_group: Vec<Option<u32>> = vec![None; groups.len()];
    let mut sources: Vec<u16> = Vec::new();
    let mut op_bits: Vec<(u32, u32)> = Vec::new();
    for g in 0..groups.len() {
        let size = groups.size(g);
        if pinned.get(g).copied().unwrap_or(true) || !(1..=4).contains(&size) {
            continue;
        }
        let Some(iv) = intervals[g] else { continue };
        if !iv.written_first {
            continue;
        }
        let dst = groups.starts[g] as u16;
        let src = match shader.ops.get(iv.start).copied() {
            Some(Op::Mov { dst: d, src }) if size == 1 && d == dst && d != src => src,
            Some(Op::VecMov { count, dst: d, src }) if usize::from(count) == size && d == dst => {
                if d == src {
                    continue;
                }
                src
            }
            _ => continue,
        };
        let Some(&source_group) = groups.of.get(src as usize) else {
            continue;
        };
        if source_group == g
            || pinned.get(source_group).copied().unwrap_or(true)
            || groups.size(source_group) != size
            || groups.starts[source_group] != src as usize
        {
            continue;
        }
        let dst_range = dst as usize..dst as usize + size;
        if dst_range
            .clone()
            .any(|r| candidate.get(r).copied().flatten().is_some())
        {
            continue;
        }
        let bit = sources.len() as u32;
        op_bits.push((iv.start as u32, bit));
        for r in dst_range {
            if let Some(slot) = candidate.get_mut(r) {
                *slot = Some(bit);
            }
        }
        bit_of_group[g] = Some(bit);
        sources.push(src);
    }
    if sources.is_empty() {
        return (copies, vec![false; groups.len()]);
    }
    // Sharing a register is only safe when the copy runs before every read of `dst`; otherwise
    // the read would see the source where `dst` still holds its earlier value.
    op_bits.sort_unstable_by_key(|&(op, _)| op);
    let ins = must_reach(&shader.ops, &op_bits, sources.len() as u32);
    let mut dominated = vec![true; sources.len()];
    let mut reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let Some(bit) = candidate.get(r as usize).copied().flatten() else {
                continue;
            };
            if !ins.bit_set(i, bit) {
                dominated[bit as usize] = false;
            }
        }
    }
    // A copy at a loop top of a value the loop never rewrites may share the invariant's register
    // even though the invariant stays live across the whole loop, because the copy is the
    // destination's only write and both then hold the same value.
    let writes = count_writes(&shader.ops, shader.num_regs);
    let in_loop = loop_body_ops(&shader.ops);
    let mut written_in_loop = vec![false; shader.num_regs];
    for (i, op) in shader.ops.iter().enumerate() {
        if in_loop.get(i).copied().unwrap_or(false) {
            mark_writes(op, &mut written_in_loop, true);
        }
    }
    let mut loop_share = vec![false; groups.len()];
    for (g, &bit) in bit_of_group.iter().enumerate() {
        if let Some(bit) = bit {
            if dominated[bit as usize] {
                let src = sources[bit as usize];
                copies[g] = Some(src);
                let size = groups.size(g);
                let dst = groups.starts[g];
                let copy_in_loop =
                    intervals[g].is_some_and(|iv| in_loop.get(iv.start).copied().unwrap_or(false));
                loop_share[g] = copy_in_loop
                    && (0..size).all(|k| writes.get(dst + k).copied().unwrap_or(0) == 1)
                    && (0..size).all(|k| {
                        !written_in_loop
                            .get(src as usize + k)
                            .copied()
                            .unwrap_or(true)
                    });
            }
        }
    }
    (copies, loop_share)
}

/// The allocator slots `src..src + size` already occupy, when they are the allocator's own
/// contiguous region and every slot's last use is at or before `start`, so the copy can write
/// them in place.
fn coalesced_at(
    busy_until: &[usize],
    map: &[u16],
    base: usize,
    src: u16,
    size: usize,
    start: usize,
) -> Option<usize> {
    let slot = map.get(src as usize).copied()? as usize;
    if slot < base {
        return None;
    }
    let at = slot - base;
    let free = busy_until
        .get(at..at + size)?
        .iter()
        .all(|&end| end <= start);
    free.then_some(at)
}

/// Drops `Mov`/`VecMov` ops that allocation turned into identity writes, retargeting jumps.
fn drop_identity_moves(ops: Vec<Op>) -> Vec<Op> {
    let keep: Vec<bool> = ops
        .iter()
        .map(|op| {
            !matches!(
                op,
                Op::Mov { dst, src } | Op::VecMov { dst, src, .. } if dst == src
            )
        })
        .collect();
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// Removes a `Mov`/`VecMov` copy by moving the producer onto the copy's destination. The
/// allocator can only coalesce a group whose first touch is the copy, so a value re-read from an
/// earlier live range never merges; here the producer simply writes the destination instead.
/// Reads of the destination before the copy keep their old value because only the copy moves.
#[inline(never)]
fn coalesce_copy_chains(shader: &mut CompiledShader) -> bool {
    let n = shader.num_regs;
    if shader.ops.len() < 2 {
        return false;
    }
    if !shader
        .ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. } | Op::VecMov { .. }))
    {
        return false;
    }
    let blocks = block_ids(&shader.ops);
    let mut fixed = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if let Some(slot) = fixed.get_mut(r as usize) {
            *slot = true;
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if let Some(slot) = fixed.get_mut(r as usize) {
            *slot = true;
        }
    }
    let mut drop = vec![false; shader.ops.len()];
    let mut any = false;
    for i in 0..shader.ops.len() {
        let (count, dst, src) = match shader.ops[i] {
            Op::Mov { dst, src } => (1u16, dst, src),
            Op::VecMov { count, dst, src } => (u16::from(count), dst, src),
            _ => continue,
        };
        if count == 0 || dst == src || ranges_overlap(dst, src, count) {
            continue;
        }
        let block = blocks[i];
        let stop = i.saturating_sub(MAX_LOCAL_SCAN);
        // Every lane must be produced in this block by an op whose whole written run is part of
        // the copied range, so renaming it moves exactly the lanes the copy moved.
        let mut plan: Vec<(usize, u16, u16, u16)> = Vec::new();
        let mut lane = 0u16;
        let mut ok = true;
        while lane < count {
            let found = (stop..i)
                .rev()
                .find(|&p| blocks[p] == block && op_writes_reg(&shader.ops[p], src + lane));
            let Some(p) = found else {
                ok = false;
                break;
            };
            let Some((base, width)) = tail_alu_dst(&mut shader.ops[p]) else {
                ok = false;
                break;
            };
            let (base, width) = (*base, width);
            if base != src + lane
                || width > count - lane
                || fixed.get((src + lane) as usize).copied().unwrap_or(true)
            {
                ok = false;
                break;
            }
            plan.push((p, base, dst + lane, width));
            lane += width;
        }
        if !ok || plan.is_empty() {
            continue;
        }
        let clear = plan.iter().all(|&(p, base, to, width)| {
            !(p + 1..i).any(|k| {
                op_reads_range(&shader.ops[k], base, width)
                    || op_reads_range(&shader.ops[k], to, width)
                    || op_writes_range(&shader.ops[k], to, width)
            })
        });
        if !clear || !value_dead_after(&shader.ops, &blocks, src, count, i) {
            continue;
        }
        for &(p, _, to, width) in &plan {
            if let Some((slot, w)) = tail_alu_dst(&mut shader.ops[p]) {
                debug_assert_eq!(w, width);
                *slot = to;
            }
        }
        drop[i] = true;
        any = true;
    }
    if !any {
        return false;
    }
    let keep: Vec<bool> = drop.iter().map(|&d| !d).collect();
    shader.ops = retain_ops(std::mem::take(&mut shader.ops), &keep);
    true
}

/// Register slots the fixed fast path covers (`vm::FAST_REG_CAP`): 256 x 64 B = 16 KiB. Past it
/// the VM falls back to the wide interpreter, so the allocator's ceiling is a performance cliff.
const FAST_REG_LIMIT: usize = 256;

/// Registers kept free below `FAST_REG_LIMIT`: the slow-path cliff is ~16% and one future pass
/// must not silently cross it, so rematerialization aims for `FAST_REG_LIMIT - FAST_REG_MARGIN`.
const FAST_REG_MARGIN: usize = 4;

/// Unpins the cheapest body constants as `LoadConst` rematerializations until the register file
/// fits the fast path with margin: a pinned constant costs one register for the whole body, so a
/// shader near the cap can drop back under it by re-splatting its coldest constants.
#[inline(never)]
fn rematerialize_overflow_constants(shader: &mut CompiledShader) {
    let target = FAST_REG_LIMIT - FAST_REG_MARGIN;
    // One round removes as many pins as the projected count needs; the second allocation can
    // still land high when the splats widen live ranges, so repeat until the target holds.
    for _ in 0..8 {
        if shader.num_regs <= target {
            return;
        }
        // Past the cap any candidate earns its splats; once the cap holds, only a single-block,
        // non-loop splat is cheap enough to spend on margin alone.
        let cheap_only = shader.num_regs <= FAST_REG_LIMIT;
        if !rematerialize_round(shader, target, cheap_only) {
            // No candidate left at this cost: at or below the cap still runs the fast path, so
            // accept the smaller margin instead of paying for more splats.
            return;
        }
    }
}

/// Marks the ops inside each backward-jump loop body, from its test through its back edge.
fn loop_body_ops(ops: &[Op]) -> Vec<bool> {
    let mut inside = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let target = match *op {
            Op::LoopEnd { target } | Op::Jump { target } => target as usize,
            _ => continue,
        };
        if target > i {
            continue;
        }
        if let Some(range) = inside.get_mut(target..=i) {
            range.fill(true);
        }
    }
    inside
}

/// One rematerialization round: splats the cheapest body constants into their registers before
/// each straight-line block that reads them, then re-allocates. `cheap_only` restricts the
/// candidates to single-block, non-loop reads once the cap holds. Candidates rank by splats times
/// live span, loop membership, span, and uses, so a cold single-block constant wins.
#[inline(never)]
fn rematerialize_round(shader: &mut CompiledShader, target: usize, cheap_only: bool) -> bool {
    let n = shader.num_regs;
    if shader.ops.is_empty() {
        return false;
    }
    let mut written = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut written, true);
    }
    let mut setup_reads = vec![false; n.max(max_reg(&shader.setup_ops))];
    for op in &shader.setup_ops {
        mark_reads(op, &mut setup_reads, true);
    }
    let reads = count_reads(&shader.ops, n);
    let blocks = block_ids(&shader.ops);
    let in_loop = loop_body_ops(&shader.ops);
    let mut first = vec![usize::MAX; n];
    let mut last = vec![0usize; n];
    let mut splats = vec![0u32; n];
    let mut last_block = vec![u32::MAX; n];
    let mut looped = vec![false; n];
    let mut op_reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        op_reads.clear();
        op.collect_reads(&mut op_reads);
        for &r in &op_reads {
            let slot = r as usize;
            if slot >= n {
                continue;
            }
            first[slot] = first[slot].min(i);
            last[slot] = i;
            if last_block[slot] != blocks[i] {
                splats[slot] += 1;
                last_block[slot] = blocks[i];
            }
            looped[slot] |= in_loop[i];
        }
    }
    let mut candidates: Vec<(u64, u8, u32, u32, u16, u32)> = Vec::new();
    for &(r, v) in &shader.const_inits {
        let slot = r as usize;
        if written.get(slot).copied().unwrap_or(true)
            || setup_reads.get(r as usize).copied().unwrap_or(false)
        {
            continue;
        }
        let uses = reads.get(slot).copied().unwrap_or(0);
        if uses > 0 {
            // A cheap candidate is read once in one straight-line block: one splat, one register.
            if cheap_only && (looped[slot] || splats[slot] > 1) {
                continue;
            }
            let span = last[slot].saturating_sub(first[slot]) as u32;
            let cost = u64::from(splats[slot]) * (u64::from(span) + 1);
            candidates.push((cost, u8::from(looped[slot]), span, uses, r, v.to_bits()));
        }
    }
    // Each unpinned constant frees at most one register, so a shader with too few candidates can
    // never reach the cap: leave it alone rather than paying for splats it cannot use.
    if n.saturating_sub(candidates.len()) > FAST_REG_LIMIT {
        return false;
    }
    // Cheapest first: one single-use constant in one block costs one `LoadConst` and frees a
    // register, while a constant spread across the body costs several splats and frees nothing.
    candidates.sort_unstable();
    let want = n.saturating_sub(target).max(1).min(candidates.len());
    let selected: Vec<(u16, u32)> = candidates
        .into_iter()
        .take(want)
        .map(|(_, _, _, _, r, bits)| (r, bits))
        .collect();
    if selected.is_empty() {
        return false;
    }

    let ops = std::mem::take(&mut shader.ops);
    let mut inserts: Vec<(usize, Op)> = Vec::new();
    for &(c, bits) in &selected {
        let idx = match shader.const_pool.iter().position(|&b| b == bits) {
            Some(p) => p,
            None => {
                shader.const_pool.push(bits);
                shader.const_pool.len() - 1
            }
        };
        // One splat per straight-line block is enough: only this pass writes the register now,
        // so the definition reaches every later use in its block.
        let mut defined: Option<u32> = None;
        for (i, op) in ops.iter().enumerate() {
            if !op.reads_reg(c) || defined == Some(blocks[i]) {
                continue;
            }
            inserts.push((
                i,
                Op::LoadConst {
                    dst: c,
                    idx: idx as u16,
                },
            ));
            defined = Some(blocks[i]);
        }
    }
    if inserts.is_empty() {
        shader.ops = ops;
        return false;
    }
    inserts.sort_by_key(|&(at, _)| at);
    let mut out = Vec::with_capacity(ops.len() + inserts.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut pending = inserts.into_iter().peekable();
    for (i, &op) in ops.iter().enumerate() {
        // A jump into a splat's use must land on the splat instead.
        remap[i] = out.len() as u32;
        while let Some(&(at, load)) = pending.peek() {
            if at != i {
                break;
            }
            out.push(load);
            pending.next();
        }
        out.push(op);
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    shader
        .const_inits
        .retain(|&(r, _)| !selected.iter().any(|&(c, _)| c == r));
    allocate_registers(shader);
    true
}

/// A scalar register's statically known origin, used to recognize trivial fragment shaders.
#[derive(Clone, Copy)]
enum ScalarSrc {
    Const(u32),
    Uniform(u16),
    Input(u16),
    Sample {
        sampler: u8,
        u: u16,
        v: u16,
        channel: u8,
    },
}

fn store_scalar(src: &mut [Option<ScalarSrc>], dst: u16, value: ScalarSrc) -> bool {
    match src.get_mut(dst as usize) {
        Some(slot) => {
            *slot = Some(value);
            true
        }
        None => false,
    }
}

/// Bitmask of the `builtin_id::*` slots `ops` loads (`1 << id`), for the VM's builtin-table
/// fast path.
fn loaded_builtin_mask(ops: &[Op]) -> u16 {
    let mut mask = 0u16;
    for op in ops {
        if let Op::LoadBuiltin { id, .. } = *op {
            if id < 16 {
                mask |= 1u16 << id;
            }
        }
    }
    mask
}

/// Recognizes fragment shaders whose output is one constant, uniform, varying, or 2D sample,
/// so the rasterizer can skip the VM. Clears `reflection.trivial` otherwise.
#[inline(never)]
pub fn classify_trivial(shader: &mut CompiledShader) {
    shader.reflection.trivial = None;
    if shader.stage != ShaderStage::Fragment || shader.reflection.uses_discard {
        return;
    }
    // A `gl_FragColor = ...` shader ends in one lane-retiring `ReturnVec4`, not control flow.
    // Any other control op (mask push/pop, jump, discard, non-trailing return) rules it out.
    let body = match shader.ops.split_last() {
        Some((Op::ReturnVec4 { .. }, body)) => body,
        _ => &shader.ops[..],
    };
    let blocked = |op: &Op| op.is_control() || matches!(op, Op::Discard);
    if body.iter().chain(shader.setup_ops.iter()).any(blocked) {
        return;
    }
    let n = shader.num_regs;
    let mut src: Vec<Option<ScalarSrc>> = vec![None; n];
    for &(r, v) in &shader.const_inits {
        let i = r as usize;
        if i >= n || src[i].is_some() {
            return;
        }
        src[i] = Some(ScalarSrc::Const(v.to_bits()));
    }
    for &(r, idx) in &shader.uniform_inits {
        let i = r as usize;
        if i >= n || src[i].is_some() {
            return;
        }
        src[i] = Some(ScalarSrc::Uniform(idx));
    }

    let mut stores: [Option<u16>; 4] = [None; 4];
    let mut samples = 0usize;
    for op in shader.setup_ops.iter().chain(shader.ops.iter()) {
        match *op {
            Op::UniformSpan { .. } => {}
            Op::LoadInput { dst, slot } => {
                if !store_scalar(&mut src, dst, ScalarSrc::Input(slot)) {
                    return;
                }
            }
            Op::VecLoadInput { dst, slot, count } => {
                for c in 0..count as u16 {
                    let value = ScalarSrc::Input(slot.wrapping_add(c));
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::LoadConst { dst, idx } => {
                let Some(&bits) = shader.const_pool.get(idx as usize) else {
                    return;
                };
                if !store_scalar(&mut src, dst, ScalarSrc::Const(bits)) {
                    return;
                }
            }
            Op::Mov { dst, src: from } | Op::MaskedMov { dst, src: from } => {
                let Some(value) = src.get(from as usize).copied().flatten() else {
                    return;
                };
                if !store_scalar(&mut src, dst, value) {
                    return;
                }
            }
            Op::VecMov {
                count,
                dst,
                src: from,
            }
            | Op::VecMaskedMov {
                count,
                dst,
                src: from,
            } => {
                for c in 0..count as u16 {
                    let Some(value) = src.get(from.wrapping_add(c) as usize).copied().flatten()
                    else {
                        return;
                    };
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::Sample2D { dst, sampler, u, v } => {
                samples += 1;
                for c in 0..4u16 {
                    let value = ScalarSrc::Sample {
                        sampler,
                        u,
                        v,
                        channel: c as u8,
                    };
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::StoreOutput { slot, src: from } => {
                let Some(slot) = stores.get_mut(slot as usize) else {
                    return;
                };
                if slot.is_some() {
                    return;
                }
                *slot = Some(from);
            }
            Op::VecStoreOutput {
                slot,
                src: from,
                count,
            } => {
                for c in 0..count as u16 {
                    let Some(slot) = stores.get_mut(slot.wrapping_add(c) as usize) else {
                        return;
                    };
                    if slot.is_some() {
                        return;
                    }
                    *slot = Some(from.wrapping_add(c));
                }
            }
            Op::ReturnVec4 { src: base } => {
                for (c, slot) in stores.iter_mut().enumerate() {
                    if slot.is_some() {
                        return;
                    }
                    *slot = Some(base.wrapping_add(c as u16));
                }
            }
            _ => return,
        }
    }

    let mut values = [ScalarSrc::Const(0); 4];
    for (i, slot) in stores.iter().enumerate() {
        let Some(reg) = *slot else { return };
        let Some(value) = src.get(reg as usize).copied().flatten() else {
            return;
        };
        values[i] = value;
    }

    use ScalarSrc::*;
    if samples != 0 {
        classify_sampled(shader, &src, values, samples);
        return;
    }
    if let [Const(b0), Const(b1), Const(b2), Const(b3)] = values {
        shader.reflection.trivial = Some(TrivialFragment::ConstantColor([b0, b1, b2, b3]));
        return;
    }
    if let [Uniform(u0), Uniform(u1), Uniform(u2), Uniform(u3)] = values {
        if u1 == u0.wrapping_add(1) && u2 == u1.wrapping_add(1) && u3 == u2.wrapping_add(1) {
            shader.reflection.trivial = Some(TrivialFragment::UniformColor { uniform_offset: u0 });
        }
        return;
    }
    if let [Input(s0), Input(s1), Input(s2), Input(s3)] = values {
        if s1 == s0.wrapping_add(1) && s2 == s1.wrapping_add(1) && s3 == s2.wrapping_add(1) {
            shader.reflection.trivial = Some(TrivialFragment::VaryingColor { varying_slot: s0 });
        }
    }
}

/// Recognizes `texture2D(sampler, uv)` written to all four channels from one `Sample2D`.
fn classify_sampled(
    shader: &mut CompiledShader,
    src: &[Option<ScalarSrc>],
    values: [ScalarSrc; 4],
    samples: usize,
) {
    use ScalarSrc::*;
    if samples != 1 {
        return;
    }
    let [Sample {
        sampler,
        u,
        v,
        channel: 0,
    }, Sample {
        sampler: s1,
        u: u1,
        v: v1,
        channel: 1,
    }, Sample {
        sampler: s2,
        u: u2,
        v: v2,
        channel: 2,
    }, Sample {
        sampler: s3,
        u: u3,
        v: v3,
        channel: 3,
    }] = values
    else {
        return;
    };
    if sampler != s1 || sampler != s2 || sampler != s3 {
        return;
    }
    if u != u1 || u != u2 || u != u3 || v != v1 || v != v2 || v != v3 {
        return;
    }
    let (Some(Input(su)), Some(Input(sv))) = (
        src.get(u as usize).copied().flatten(),
        src.get(v as usize).copied().flatten(),
    ) else {
        return;
    };
    if sv == su.wrapping_add(1) {
        shader.reflection.trivial = Some(TrivialFragment::Sampled2D {
            sampler_slot: sampler,
            uv_varying_slot: su,
        });
    }
}

/// The lane mask a comparison yields for two scalar operands, matching `Lane16`'s bit pattern.
#[inline(never)]
fn cmp_bits(op: CmpOp, a: f32, b: f32) -> u32 {
    let (a, b) = (Lane4::splat_f32(a), Lane4::splat_f32(b));
    let mask = match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    };
    mask.to_bits()[0]
}

/// One block-local structural fact about a register, stamped with the block epoch and the write
/// versions of its inputs, so a write invalidates it in O(1) without scanning the table.
#[derive(Clone, Copy)]
struct RelSlot {
    epoch: u32,
    value: (u16, u16),
    ver_a: u32,
    ver_b: u32,
}

impl RelSlot {
    const EMPTY: Self = Self {
        epoch: 0,
        value: (0, 0),
        ver_a: 0,
        ver_b: 0,
    };
}

/// Resets a relation table to `len` empty slots through an iterator extend, which lowers to a
/// bulk zero fill instead of v128 stores that V8 spills across its loop stack check.
#[inline]
fn reset_rel_slots(slots: &mut Vec<RelSlot>, len: usize) {
    slots.clear();
    slots.extend((0..len).map(|_| RelSlot::EMPTY));
}

/// Grows a relation table to `len` with the same bulk zero fill.
#[inline]
fn extend_rel_slots(slots: &mut Vec<RelSlot>, len: usize) {
    let add = len.saturating_sub(slots.len());
    if add != 0 {
        slots.extend((0..add).map(|_| RelSlot::EMPTY));
    }
}

/// Draw-constant tracking for the algebraic fold. Only registers that `ops` never write, plus
/// the fresh registers folded values are stored in, are treated as constants, so loop induction
/// variables and conditionally reassigned registers are never folded.
#[derive(Default)]
struct ConstFold {
    /// Bit pattern of each register known to hold a constant at the current program point.
    known: RegMap<u32>,
    /// Bit pattern of registers constant for the whole draw, safe across control flow.
    immutable: RegMap<u32>,
    /// Constant register per `f32` bit pattern, so folded values reuse `const_inits` entries.
    by_bits: Box<FxHashMap<u32, u16>>,
    /// `const_inits` entries created for folded values, appended after the pass.
    created: Vec<(u16, f32)>,
    /// Next free register for a folded constant.
    next: u16,
    /// Registers holding the negation of another register in the current block.
    neg_of: Vec<RelSlot>,
    /// Registers holding an `Abs` result in the current block.
    abs_set: Vec<u32>,
    /// Registers holding an integral result of a rounding op in the current block.
    integral_set: Vec<u32>,
    /// Registers holding the `Sqrt` of another register in the current block.
    sqrt_of: Vec<RelSlot>,
    /// Registers holding `Min`/`Max` of two registers in the current block.
    min_of: Vec<RelSlot>,
    max_of: Vec<RelSlot>,
    /// Write version per register, bumped by every write.
    ver: Vec<u32>,
    /// Current block epoch; zero marks an invalidated relation slot.
    epoch: u32,
    /// Reused per-op write list.
    scratch: Vec<u16>,
}

impl ConstFold {
    #[inline(never)]
    fn prepare(&mut self, const_inits: &[(u16, f32)], writes: &[u32], num_regs: usize) {
        let mut table_len = num_regs;
        let mut immutable_len = num_regs;
        let mut immutable_count = 0usize;
        for &(r, _) in const_inits {
            let len = r as usize + 1;
            table_len = table_len.max(len);
            if writes.get(r as usize).copied().unwrap_or(0) == 0 {
                immutable_len = immutable_len.max(len);
                immutable_count += 1;
            }
        }
        self.immutable.reset(immutable_len);
        self.known.reset(immutable_len);
        self.by_bits.clear();
        self.by_bits.reserve(immutable_count);
        for &(r, v) in const_inits {
            if writes.get(r as usize).copied().unwrap_or(0) == 0 {
                let bits = v.to_bits();
                self.immutable.set_in_range(r, bits);
                self.known.set_in_range(r, bits);
                self.by_bits.entry(bits).or_insert(r);
            }
        }
        self.next = num_regs.min(u16::MAX as usize) as u16;
        self.created.clear();
        reset_rel_slots(&mut self.neg_of, table_len);
        self.abs_set.clear();
        self.abs_set.resize(table_len, 0);
        self.integral_set.clear();
        self.integral_set.resize(table_len, 0);
        reset_rel_slots(&mut self.sqrt_of, table_len);
        reset_rel_slots(&mut self.min_of, table_len);
        reset_rel_slots(&mut self.max_of, table_len);
        self.ver.clear();
        self.ver.resize(table_len, 0);
        self.epoch = 1;
        self.scratch.clear();
    }

    fn ensure(&mut self, r: u16) {
        let len = r as usize + 1;
        if len > self.ver.len() {
            self.ver.resize(len, 0);
            extend_rel_slots(&mut self.neg_of, len);
            self.abs_set.resize(len, 0);
            self.integral_set.resize(len, 0);
            extend_rel_slots(&mut self.sqrt_of, len);
            extend_rel_slots(&mut self.min_of, len);
            extend_rel_slots(&mut self.max_of, len);
        }
    }

    fn version(&self, r: u16) -> u32 {
        self.ver.get(r as usize).copied().unwrap_or(0)
    }

    fn bump_epoch(&mut self) {
        if self.epoch == u32::MAX {
            self.neg_of.fill(RelSlot::EMPTY);
            self.abs_set.fill(0);
            self.integral_set.fill(0);
            self.sqrt_of.fill(RelSlot::EMPTY);
            self.min_of.fill(RelSlot::EMPTY);
            self.max_of.fill(RelSlot::EMPTY);
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
    }

    #[inline(never)]
    fn reset(&mut self) {
        self.known.copy_from(&self.immutable);
        self.bump_epoch();
    }

    fn rel_unary(&self, table: &[RelSlot], key: u16) -> Option<u16> {
        let slot = table.get(key as usize)?;
        if slot.epoch != self.epoch {
            return None;
        }
        let src = slot.value.0;
        (self.version(src) == slot.ver_a).then_some(src)
    }

    fn rel_minmax(&self, table: &[RelSlot], inner: u16, outer: u16) -> Option<u16> {
        let slot = table.get(inner as usize)?;
        if slot.epoch != self.epoch {
            return None;
        }
        let (x, y) = slot.value;
        if outer != x && outer != y {
            return None;
        }
        if self.version(x) != slot.ver_a || self.version(y) != slot.ver_b {
            return None;
        }
        Some(inner)
    }

    fn value(&self, r: u16) -> Option<f32> {
        self.known.get(r).map(f32::from_bits)
    }

    fn finite(&self, r: u16) -> Option<f32> {
        self.value(r).filter(|v| v.is_finite())
    }

    fn is_zero(&self, r: u16) -> bool {
        self.value(r) == Some(0.0)
    }

    fn is_one(&self, r: u16) -> bool {
        self.value(r) == Some(1.0)
    }

    fn is_minus_one(&self, r: u16) -> bool {
        self.value(r) == Some(-1.0)
    }

    /// The register holding `value`, reusing a `const_inits` entry with the same bit pattern or
    /// allocating a fresh one.
    fn constant(&mut self, value: f32) -> Option<u16> {
        let bits = value.to_bits();
        if let Some(&r) = self.by_bits.get(&bits) {
            return Some(r);
        }
        if self.next == u16::MAX {
            return None;
        }
        let r = self.next;
        self.next += 1;
        self.ensure(r);
        self.by_bits.insert(bits, r);
        self.immutable.insert(r, bits);
        self.known.insert(r, bits);
        self.created.push((r, value));
        Some(r)
    }

    /// Folds `dst = value` into a `Mov` of a constant register, unless the result is not finite.
    fn fold(&mut self, dst: u16, value: f32) -> Option<Op> {
        if !value.is_finite() {
            return None;
        }
        self.constant(value).map(|src| Op::Mov { dst, src })
    }

    fn zero_mov(&mut self, dst: u16) -> Option<Op> {
        self.constant(0.0).map(|src| Op::Mov { dst, src })
    }

    fn unary(&mut self, dst: u16, src: u16, f: impl Fn(f32) -> f32) -> Option<Op> {
        let x = self.finite(src)?;
        self.fold(dst, f(x))
    }

    /// Folds a rounding op whose source already holds an integral result; rounding is the
    /// identity on integral floats, including `-0.0`, infinities, and NaNs.
    fn rounding(&mut self, dst: u16, src: u16, f: impl Fn(f32) -> f32) -> Option<Op> {
        if self.integral_set.get(src as usize).copied() == Some(self.epoch) {
            return Some(Op::Mov { dst, src });
        }
        self.unary(dst, src, f)
    }

    fn binary(&mut self, dst: u16, a: u16, b: u16, f: impl Fn(f32, f32) -> f32) -> Option<Op> {
        let x = self.finite(a)?;
        let y = self.finite(b)?;
        self.fold(dst, f(x, y))
    }

    fn add(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x + y);
        }
        if self.is_zero(b) {
            return Some(Op::Mov { dst, src: a });
        }
        if self.is_zero(a) {
            return Some(Op::Mov { dst, src: b });
        }
        None
    }

    fn sub(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x - y);
        }
        if self.is_zero(b) {
            return Some(Op::Mov { dst, src: a });
        }
        None
    }

    fn mul(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            return self.fold(dst, x * y);
        }
        if self.is_zero(a) || self.is_zero(b) {
            return self.zero_mov(dst);
        }
        if self.is_one(b) {
            return Some(Op::Mov { dst, src: a });
        }
        if self.is_one(a) {
            return Some(Op::Mov { dst, src: b });
        }
        if self.is_minus_one(b) {
            return Some(Op::Neg { dst, src: a });
        }
        if self.is_minus_one(a) {
            return Some(Op::Neg { dst, src: b });
        }
        None
    }

    /// Folds `a * b + c` on draw constants and applies the fast-math identities a compiler may
    /// assume: a zero factor drops the product, a zero addend drops the add, and a one factor
    /// drops the multiply.
    fn mul_add(&mut self, dst: u16, a: u16, b: u16, c: u16) -> Option<Op> {
        if let (Some(x), Some(y), Some(z)) = (self.finite(a), self.finite(b), self.finite(c)) {
            return self.fold(dst, x * y + z);
        }
        if self.is_zero(a) || self.is_zero(b) {
            return Some(Op::Mov { dst, src: c });
        }
        if self.is_zero(c) {
            return Some(Op::Mul { dst, a, b });
        }
        if self.is_one(a) {
            return Some(Op::Add { dst, a: b, b: c });
        }
        if self.is_one(b) {
            return Some(Op::Add { dst, a, b: c });
        }
        None
    }

    fn div(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        if let (Some(x), Some(y)) = (self.finite(a), self.finite(b)) {
            if y != 0.0 {
                return self.fold(dst, x / y);
            }
        }
        if self.is_one(b) {
            return Some(Op::Mov { dst, src: a });
        }
        None
    }

    /// Folds `select(cond, t, f)`: identical arms collapse to a copy, and a draw-constant
    /// condition picks the arm its mask bits select.
    fn select(&mut self, dst: u16, cond: u16, t: u16, f: u16) -> Option<Op> {
        if t == f {
            return Some(Op::Mov { dst, src: t });
        }
        let bits = self.value(cond)?.to_bits();
        match bits {
            0 => Some(Op::Mov { dst, src: f }),
            u32::MAX => Some(Op::Mov { dst, src: t }),
            _ => None,
        }
    }

    /// Folds `dst = bits` into a `Mov` of a constant register, preserving mask and NaN patterns.
    fn fold_bits(&mut self, dst: u16, bits: u32) -> Option<Op> {
        self.constant(f32::from_bits(bits))
            .map(|src| Op::Mov { dst, src })
    }

    fn compare(&mut self, dst: u16, a: u16, b: u16, op: CmpOp) -> Option<Op> {
        let (x, y) = (self.value(a)?, self.value(b)?);
        self.fold_bits(dst, cmp_bits(op, x, y))
    }

    /// Folds `step(edge, x)` to the `0.0`/`1.0` bits `x >= edge` selects, NaN included.
    fn step(&mut self, dst: u16, edge: u16, x: u16) -> Option<Op> {
        let (e, v) = (self.value(edge)?, self.value(x)?);
        let one = if v >= e { 1.0f32 } else { 0.0 };
        self.fold_bits(dst, one.to_bits())
    }

    fn bitwise(&mut self, dst: u16, a: u16, b: u16, f: impl Fn(u32, u32) -> u32) -> Option<Op> {
        let (x, y) = (self.value(a)?.to_bits(), self.value(b)?.to_bits());
        self.fold_bits(dst, f(x, y))
    }

    fn bit_not(&mut self, dst: u16, src: u16) -> Option<Op> {
        self.fold_bits(dst, !self.value(src)?.to_bits())
    }

    /// The three finite constants held at `base..base + 3`.
    fn vector3(&self, base: u16) -> Option<[f32; 3]> {
        Some([
            self.finite(base)?,
            self.finite(base.wrapping_add(1))?,
            self.finite(base.wrapping_add(2))?,
        ])
    }

    /// Folds `dot(a, b)` when one side is a constant with at most one non-zero lane, matching the
    /// VM's `a0*b0 + a1*b1 + a2*b2` evaluation order.
    fn dot3(&mut self, dst: u16, a: u16, b: u16) -> Option<Op> {
        let ca = self.vector3(a);
        let cb = self.vector3(b);
        if let (Some(va), Some(vb)) = (ca, cb) {
            return self.fold(dst, (va[0] * vb[0] + va[1] * vb[1]) + va[2] * vb[2]);
        }
        let (constant, other, constant_base) = match (ca, cb) {
            (Some(c), None) => (c, b, a),
            (None, Some(c)) => (c, a, b),
            _ => return None,
        };
        let mut nonzero = None;
        for (k, &value) in constant.iter().enumerate() {
            if value.to_bits() == 0 {
                continue;
            }
            if nonzero.is_some() {
                return None;
            }
            nonzero = Some(k);
        }
        let Some(k) = nonzero else {
            return self.zero_mov(dst);
        };
        let src = other.wrapping_add(k as u16);
        if constant[k] == 1.0 {
            return Some(Op::Mov { dst, src });
        }
        if constant[k] == -1.0 {
            return Some(Op::Neg { dst, src });
        }
        Some(Op::Mul {
            dst,
            a: src,
            b: constant_base.wrapping_add(k as u16),
        })
    }

    /// The replacement for `op` when it folds to a constant or matches a fast-math identity.
    #[inline(never)]
    fn rewrite(&mut self, op: Op) -> Option<Op> {
        match op {
            Op::Add { dst, a, b } => self.add(dst, a, b),
            Op::Sub { dst, a, b } => self.sub(dst, a, b),
            Op::Mul { dst, a, b } => self.mul(dst, a, b),
            Op::MulAdd { dst, a, b, c } => self.mul_add(dst, a, b, c),
            Op::Div { dst, a, b } => {
                if self.is_one(a) {
                    if let Some(src) = self.rel_unary(&self.sqrt_of, b) {
                        return Some(Op::Rsqrt { dst, src });
                    }
                }
                self.div(dst, a, b)
            }
            Op::Dot3 { dst, a, b } => self.dot3(dst, a, b),
            Op::Select { dst, cond, t, f } => self.select(dst, cond, t, f),
            Op::Lt { dst, a, b } => self.compare(dst, a, b, CmpOp::Lt),
            Op::Le { dst, a, b } => self.compare(dst, a, b, CmpOp::Le),
            Op::Gt { dst, a, b } => self.compare(dst, a, b, CmpOp::Gt),
            Op::Ge { dst, a, b } => self.compare(dst, a, b, CmpOp::Ge),
            Op::Eq { dst, a, b } => self.compare(dst, a, b, CmpOp::Eq),
            Op::Ne { dst, a, b } => self.compare(dst, a, b, CmpOp::Ne),
            Op::Step { dst, edge, x } => self.step(dst, edge, x),
            Op::And { dst, a, b } => self.bitwise(dst, a, b, |x, y| x & y),
            Op::Or { dst, a, b } => self.bitwise(dst, a, b, |x, y| x | y),
            Op::Not { dst, src } => self.bit_not(dst, src),
            Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f,
            } => {
                let src = match self.value(cond)?.to_bits() {
                    0 => f,
                    u32::MAX => t,
                    _ => return None,
                };
                Some(Op::VecMov { count, dst, src })
            }
            Op::Neg { dst, src } => {
                if let Some(inner) = self.rel_unary(&self.neg_of, src) {
                    return Some(Op::Mov { dst, src: inner });
                }
                self.unary(dst, src, |x| -x)
            }
            Op::Abs { dst, src } => {
                if self.abs_set.get(src as usize).copied() == Some(self.epoch) {
                    return Some(Op::Mov { dst, src });
                }
                self.unary(dst, src, f32::abs)
            }
            Op::Floor { dst, src } => self.rounding(dst, src, f32::floor),
            Op::Fract { dst, src } => self.unary(dst, src, |x: f32| x - x.floor()),
            Op::Ceil { dst, src } => self.rounding(dst, src, f32::ceil),
            Op::Trunc { dst, src } => self.rounding(dst, src, f32::trunc),
            Op::Sign { dst, src } => self.unary(dst, src, |x: f32| {
                if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }),
            Op::Sqrt { dst, src } => {
                let x = self.finite(src)?;
                if x < 0.0 {
                    return None;
                }
                self.fold(dst, x.sqrt())
            }
            // Match the VM's `Lane4::min`/`max` exactly (`a < b` / `a > b`), not `f32::min`.
            Op::Min { dst, a, b } if a == b => Some(Op::Mov { dst, src: a }),
            Op::Max { dst, a, b } if a == b => Some(Op::Mov { dst, src: a }),
            Op::Min { dst, a, b } => {
                for (outer, inner) in [(a, b), (b, a)] {
                    if self.rel_minmax(&self.min_of, inner, outer).is_some() {
                        return Some(Op::Mov { dst, src: inner });
                    }
                }
                self.binary(dst, a, b, |x, y| if x < y { x } else { y })
            }
            Op::Max { dst, a, b } => {
                for (outer, inner) in [(a, b), (b, a)] {
                    if self.rel_minmax(&self.max_of, inner, outer).is_some() {
                        return Some(Op::Mov { dst, src: inner });
                    }
                }
                self.binary(dst, a, b, |x, y| if x > y { x } else { y })
            }
            _ => None,
        }
    }

    fn write_tracked(&mut self, r: u16, mov: Option<(u16, u16)>) {
        self.ensure(r);
        let i = r as usize;
        self.neg_of[i].epoch = 0;
        self.sqrt_of[i].epoch = 0;
        self.min_of[i].epoch = 0;
        self.max_of[i].epoch = 0;
        self.abs_set[i] = 0;
        self.integral_set[i] = 0;
        self.ver[i] += 1;
        let value = match mov {
            Some((dst, src)) if dst == r => self.known.get(src),
            _ => None,
        };
        match value {
            Some(bits) => self.known.insert(r, bits),
            None => self.known.remove(r),
        }
    }

    /// Updates the tracked constants from the op that was actually emitted at this point.
    #[inline(never)]
    fn track(&mut self, op: Op) {
        let mov = match op {
            Op::Mov { dst, src } => Some((dst, src)),
            _ => None,
        };
        let mut writes = std::mem::take(&mut self.scratch);
        writes.clear();
        op.collect_writes(&mut writes);
        let any = !writes.is_empty();
        for &r in &writes {
            self.write_tracked(r, mov);
        }
        self.scratch = writes;
        if !any {
            return;
        }
        match op {
            Op::Neg { dst, src } if dst != src => {
                let ver_a = self.version(src);
                self.ensure(dst);
                self.neg_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (src, 0),
                    ver_a,
                    ver_b: 0,
                };
            }
            Op::Abs { dst, .. } => {
                self.ensure(dst);
                self.abs_set[dst as usize] = self.epoch;
            }
            Op::BitBin {
                op: BitOp::And,
                dst,
                a,
                b,
            } => {
                let mask = self.value(b).or_else(|| self.value(a)).map(|v| {
                    if v.is_finite() {
                        (v as i64) as i32
                    } else {
                        0
                    }
                });
                if mask.is_some_and(|m| (m as u32) & 0x8000_0000 == 0) {
                    self.ensure(dst);
                    self.abs_set[dst as usize] = self.epoch;
                }
            }
            Op::Floor { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Round { dst, .. } => {
                self.ensure(dst);
                self.integral_set[dst as usize] = self.epoch;
            }
            Op::Mov { dst, src }
                if self.integral_set.get(src as usize).copied() == Some(self.epoch) =>
            {
                self.ensure(dst);
                self.integral_set[dst as usize] = self.epoch;
            }
            Op::Sqrt { dst, src } if dst != src => {
                let ver_a = self.version(src);
                self.ensure(dst);
                self.sqrt_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (src, 0),
                    ver_a,
                    ver_b: 0,
                };
            }
            Op::Min { dst, a, b } if dst != a && dst != b => {
                let ver_a = self.version(a);
                let ver_b = self.version(b);
                self.ensure(dst);
                self.min_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (a, b),
                    ver_a,
                    ver_b,
                };
            }
            Op::Max { dst, a, b } if dst != a && dst != b => {
                let ver_a = self.version(a);
                let ver_b = self.version(b);
                self.ensure(dst);
                self.max_of[dst as usize] = RelSlot {
                    epoch: self.epoch,
                    value: (a, b),
                    ver_a,
                    ver_b,
                };
            }
            _ => {}
        }
    }
}

/// Folds arithmetic on draw-constant registers and applies the algebraic identities a fast-math
/// shader compiler may assume. Runs first so copy propagation and dead-op elimination clean up.
#[inline(never)]
fn fold_constants(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let n = shader.num_regs;
    let Scratch {
        ver,
        targets,
        const_fold,
        ..
    } = scratch;
    fill_write_counts(&shader.ops, n, ver);
    fill_jump_targets(&shader.ops, targets);
    const_fold.prepare(&shader.const_inits, ver.as_slice(), n);
    for (i, op) in shader.ops.iter_mut().enumerate() {
        if targets[i] {
            const_fold.reset();
        }
        if let Some(rewritten) = const_fold.rewrite(*op) {
            *op = rewritten;
        }
        const_fold.track(*op);
        if op.is_control() {
            const_fold.reset();
        }
    }
    shader.num_regs = shader.num_regs.max(const_fold.next as usize);
    shader.const_inits.append(&mut const_fold.created);
}

/// For every op index, whether a lane-retiring op can have run at or before it on some path, so
/// the mask a folded branch sat under may already have cleared lanes. `discard` and a divergent
/// `return` clear `alive`, which is what makes a masked write differ from an unmasked one; a back
/// edge that re-enters a point after a later kill counts too. One pass over the stream.
fn lane_kill_reach_all(ops: &[Op]) -> Vec<bool> {
    let kill = |op: &Op| matches!(op, Op::Discard | Op::ReturnVec4 { .. });
    // `spans` is a difference array over the loop bodies a kill-carrying back edge covers.
    let mut spans = vec![0i32; ops.len() + 1];
    let mut kills = vec![0u32; ops.len() + 1];
    for (j, op) in ops.iter().enumerate() {
        kills[j + 1] = kills[j] + u32::from(kill(op));
        if let Some(t) = op.jump_target() {
            let t = t as usize;
            if t <= j && kills[j + 1] - kills.get(t).copied().unwrap_or(0) > 0 {
                spans[t] += 1;
                spans[j + 1] -= 1;
            }
        }
    }
    let mut out = Vec::with_capacity(ops.len());
    let mut depth = 0i32;
    for i in 0..ops.len() {
        depth += spans[i];
        out.push(depth > 0 || kills[i] > 0);
    }
    out
}

/// One constant branch a sweep may drop: the push at `at`, the `MaskPop` closing it at `pop_at`,
/// an optional `MaskElse` at `skip`, and which arm the constant condition selects.
#[derive(Clone, Copy)]
struct ConstantBranch {
    at: usize,
    skip: usize,
    pop_at: usize,
    taken: bool,
}

/// Parses the branch starting at the `MaskPush`/`IfCmp` at `at`, if it is a well-formed one that
/// the pass can drop. `skip` names the `MaskPop` that closes the block (see `Builder::end_if`).
fn constant_branch_at(ops: &[Op], at: usize, taken: bool) -> Option<ConstantBranch> {
    let skip = match ops.get(at) {
        Some(Op::MaskPush { skip, .. }) | Some(Op::IfCmp { skip, .. }) => *skip as usize,
        _ => return None,
    };
    if skip <= at || skip >= ops.len() {
        return None;
    }
    let pop_at = match ops[skip] {
        Op::MaskPop => skip,
        Op::MaskElse { skip: pop } => {
            let pop_at = pop as usize;
            if pop_at <= skip || pop_at >= ops.len() || !matches!(ops[pop_at], Op::MaskPop) {
                return None;
            }
            pop_at
        }
        _ => return None,
    };
    Some(ConstantBranch {
        at,
        skip,
        pop_at,
        taken,
    })
}

/// The arm a folded branch keeps: the push it replaced and the op range that survives it.
struct KeptArm {
    at: usize,
    lo: usize,
    hi: usize,
}

/// Marks every op the branches remove, and collects the kept arm of each applied one. A branch
/// inside an arm this sweep already keeps is deferred, so its own `MaskedMov` lowering sees the
/// compacted mask depth next sweep, exactly as folding one branch at a time did.
fn mark_constant_branches(ops: &[Op], branches: &[ConstantBranch]) -> (Vec<bool>, Vec<KeptArm>) {
    let mut deleted = vec![false; ops.len()];
    let mut kept = Vec::with_capacity(branches.len());
    let mut covered = vec![false; ops.len()];
    for b in branches {
        // A branch nested inside one this sweep already drops goes with its parent.
        if deleted[b.at] || covered[b.at] {
            continue;
        }
        deleted[b.at] = true;
        let (lo, hi) = if b.taken {
            if matches!(ops[b.skip], Op::MaskElse { .. }) {
                deleted[b.skip..=b.pop_at].fill(true);
            } else {
                deleted[b.pop_at] = true;
            }
            (b.at + 1, b.skip)
        } else if matches!(ops[b.skip], Op::MaskElse { .. }) {
            deleted[b.at..b.skip].fill(true);
            deleted[b.skip] = true;
            deleted[b.pop_at] = true;
            (b.skip + 1, b.pop_at)
        } else {
            deleted[b.at..b.skip].fill(true);
            deleted[b.pop_at] = true;
            (0, 0)
        };
        covered[lo..hi].fill(true);
        kept.push(KeptArm { at: b.at, lo, hi });
    }
    (deleted, kept)
}

/// True when no surviving op jumps into a removed one, which would land on a different branch.
fn no_jump_into_deleted(ops: &[Op], deleted: &[bool]) -> bool {
    for (p, op) in ops.iter().enumerate() {
        if deleted[p] {
            continue;
        }
        if let Some(t) = op.jump_target() {
            if deleted.get(t as usize).copied().unwrap_or(false) {
                return false;
            }
        }
    }
    true
}

/// Applies one sweep's worth of constant branches, compacting the stream once. Falls back to the
/// first branch alone when the batch has an external jump into a removed region.
#[inline(never)]
fn apply_constant_branches(shader: &mut CompiledShader, branches: &[ConstantBranch]) -> bool {
    let mut attempts = [branches.len(), 1.min(branches.len())];
    for limit in std::mem::take(&mut attempts) {
        if limit == 0 {
            continue;
        }
        let (deleted, kept) = mark_constant_branches(&shader.ops, &branches[..limit]);
        if !deleted.iter().any(|&d| d) || !no_jump_into_deleted(&shader.ops, &deleted) {
            continue;
        }
        // At mask depth 0 the folded push never masked a lane, so an unmasked write matches it
        // unless a lane was already retired. The VM's masks are quad-granular (`write_batch`),
        // so an inactive quad never feeds an active one.
        let depths = mask_depths(&shader.ops);
        let reach = lane_kill_reach_all(&shader.ops);
        for arm in &kept {
            let at = arm.at;
            if depths.get(at).copied().unwrap_or(1) != 0 || reach.get(at).copied().unwrap_or(true) {
                continue;
            }
            for slot in arm.lo..arm.hi {
                let lowered = match shader.ops[slot] {
                    Op::MaskedMov { dst, src } => Some(Op::Mov { dst, src }),
                    Op::VecMaskedMov { count, dst, src } => Some(Op::VecMov { count, dst, src }),
                    _ => None,
                };
                if let Some(op) = lowered {
                    shader.ops[slot] = op;
                }
            }
        }
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        shader.ops = retain_ops(std::mem::take(&mut shader.ops), &keep);
        return true;
    }
    false
}

/// Drops `MaskPush`/`IfCmp` branches whose condition is a draw constant, so both arms become
/// straight-line ops that CSE and dead-op elimination can merge. Runs after `fold_constants`.
/// One sweep collects every foldable branch and compacts the stream once, so `F` folds cost
/// `O(ops + F)` rather than a full rescan and a fresh op vector per branch.
#[inline(never)]
fn fold_constant_branches(shader: &mut CompiledShader, scratch: &mut Scratch) {
    // Only a `MaskPush`/`IfCmp` condition can be constant, so a branch-free shader is a no-op.
    if !has_if_head(&shader.ops) {
        return;
    }
    for _ in 0..MAX_BRANCH_FOLD_SWEEPS {
        if !fold_constant_branch_sweep(shader, scratch) {
            return;
        }
    }
}

/// Value of `r` under block-local `overrides`, falling back to the immutable draw constants.
fn known_override(immutable: &RegMap<u32>, overrides: &RegMap<Option<u32>>, r: u16) -> Option<u32> {
    match overrides.get(r) {
        Some(value) => value,
        None => immutable.get(r),
    }
}

/// Sets a block-local override, recording the register so the next block boundary resets the
/// handful of entries this sweep actually wrote rather than every slot of the table.
#[inline]
fn set_override(
    overrides: &mut RegMap<Option<u32>>,
    touched: &mut Vec<u16>,
    r: u16,
    value: Option<u32>,
) {
    if !overrides.contains(r) {
        touched.push(r);
    }
    overrides.insert(r, value);
}

/// Drops `r`'s override, so lookups fall back to the immutable draw constants.
#[inline]
fn drop_override(overrides: &mut RegMap<Option<u32>>, r: u16) {
    overrides.remove(r);
}

/// Ends the current basic block, dropping every override recorded since the last boundary.
#[inline]
fn clear_overrides(overrides: &mut RegMap<Option<u32>>, touched: &mut Vec<u16>) {
    for &r in touched.iter() {
        overrides.remove(r);
    }
    touched.clear();
}

/// One sweep: finds every branch whose condition is a draw constant and applies them together.
#[inline(never)]
fn fold_constant_branch_sweep(shader: &mut CompiledShader, scratch: &mut Scratch) -> bool {
    let n = shader.num_regs;
    let Scratch {
        written,
        immutable,
        overrides,
        touched,
        targets,
        branches,
        writes_buf: writes,
        ..
    } = scratch;
    written.clear();
    written.resize(n, false);
    for op in &shader.ops {
        mark_writes(op, written, true);
    }
    fill_dense_reg_values(shader, written, immutable);
    immutable.retain(|r, _| !written.get(r as usize).copied().unwrap_or(true));
    if immutable.is_empty() {
        return false;
    }
    fill_jump_targets(&shader.ops, targets);
    overrides.reset(n);
    touched.clear();
    branches.clear();
    writes.clear();
    let mut at = 0usize;
    while at < shader.ops.len() {
        if targets[at] {
            clear_overrides(overrides, touched);
        }
        let op = shader.ops[at];
        let taken = match op {
            Op::MaskPush { cond, .. } => match known_override(immutable, overrides, cond) {
                Some(0) => Some(false),
                Some(u32::MAX) => Some(true),
                _ => None,
            },
            Op::IfCmp { op, a, b, .. } => match (
                known_override(immutable, overrides, a),
                known_override(immutable, overrides, b),
            ) {
                (Some(x), Some(y)) => match cmp_bits(op, f32::from_bits(x), f32::from_bits(y)) {
                    0 => Some(false),
                    u32::MAX => Some(true),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        if let Some(taken) = taken {
            if let Some(branch) = constant_branch_at(&shader.ops, at, taken) {
                branches.push(branch);
            }
        }
        match op {
            Op::Mov { dst, src } => match known_override(immutable, overrides, src) {
                Some(bits) => {
                    set_override(overrides, touched, dst, Some(bits));
                }
                None => {
                    if immutable.contains(dst) {
                        set_override(overrides, touched, dst, None);
                    } else {
                        drop_override(overrides, dst);
                    }
                }
            },
            _ => {
                writes.clear();
                op.collect_writes(writes);
                for &r in writes.iter() {
                    if immutable.contains(r) {
                        set_override(overrides, touched, r, None);
                    } else {
                        drop_override(overrides, r);
                    }
                }
            }
        }
        if op.is_control() {
            clear_overrides(overrides, touched);
        }
        at += 1;
    }
    if branches.is_empty() {
        return false;
    }
    apply_constant_branches(shader, branches)
}

/// Jump count per op index, so a pass can refuse blocks with an external entry.
fn jump_target_counts(ops: &[Op]) -> Vec<u32> {
    let mut counts = vec![0u32; ops.len() + 1];
    for op in ops {
        if let Some(t) = op.jump_target() {
            if let Some(slot) = counts.get_mut(t as usize) {
                *slot += 1;
            }
        }
    }
    counts
}

/// Mask-stack depth before each op, matching `verify_ops`' linear accounting.
fn mask_depths(ops: &[Op]) -> Vec<usize> {
    let mut depths = Vec::with_capacity(ops.len());
    let mut depth = 0usize;
    for op in ops {
        depths.push(depth);
        match op {
            Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. } => depth += 1,
            Op::MaskPop | Op::LoopEnd { .. } => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depths
}

/// For each op inside a loop, the `(LoopPush, LoopEnd)` range of the innermost loop, when the
/// innermost enclosing frame is a loop rather than a mask.
fn innermost_loops(ops: &[Op]) -> Vec<Option<(usize, usize)>> {
    let mut closes: Vec<Option<usize>> = vec![None; ops.len()];
    let mut stack: Vec<Option<usize>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::MaskPush { .. } | Op::IfCmp { .. } | Op::ExitIf { .. } | Op::ExitIfCmp { .. } => {
                stack.push(None)
            }
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. } => stack.push(Some(i)),
            Op::MaskPop => {
                stack.pop();
            }
            Op::LoopEnd { .. } => {
                if let Some(Some(open)) = stack.pop() {
                    closes[open] = Some(i);
                }
            }
            _ => {}
        }
    }

    let mut loops = vec![None; ops.len()];
    let mut stack: Vec<Option<usize>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if let Some(Some(open)) = stack.last().copied() {
            if let Some(close) = closes[open] {
                loops[i] = Some((open, close));
            }
        }
        match op {
            Op::MaskPush { .. } | Op::IfCmp { .. } | Op::ExitIf { .. } | Op::ExitIfCmp { .. } => {
                stack.push(None)
            }
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. } => stack.push(Some(i)),
            Op::MaskPop | Op::LoopEnd { .. } => {
                stack.pop();
            }
            _ => {}
        }
    }
    loops
}

/// Cross-lane ops whose inactive lanes can still change an active lane's result.
fn is_cross_lane(op: &Op) -> bool {
    matches!(
        op,
        Op::Sample2D { .. }
            | Op::Sample2DLod { .. }
            | Op::SampleCube { .. }
            | Op::TexelFetch2D { .. }
            | Op::TextureSize2D { .. }
            | Op::DfDx { .. }
            | Op::DfDy { .. }
            | Op::Fwidth { .. }
            | Op::StoreRegIndexed { .. }
    )
}

fn op_writes_reg(op: &Op, r: u16) -> bool {
    op.writes_reg(r)
}

fn op_reads_range(op: &Op, base: u16, count: u16) -> bool {
    op.reads_in_range(base, u32::from(count))
}

fn op_writes_range(op: &Op, base: u16, count: u16) -> bool {
    op.writes_in_range(base, u32::from(count))
}

/// Counts `Jump`/`ReturnVec4`/`Discard` up to each op index, so a pass can ask whether a branch
/// or lane retirement sits inside a range without walking it.
fn barrier_counts(ops: &[Op]) -> Vec<u32> {
    let mut counts = Vec::with_capacity(ops.len() + 1);
    counts.push(0);
    for op in ops {
        let step = u32::from(matches!(
            op,
            Op::Jump { .. } | Op::ReturnVec4 { .. } | Op::Discard
        ));
        let last = counts[counts.len() - 1];
        counts.push(last + step);
    }
    counts
}

/// True when `r` can survive the loop's back edge: it is read before an unconditional write, or
/// that write may not run before a read (nested mask, branch, or a read outside its block).
/// Every scan goes through the register's own ref lists, so the cost follows `r`, not the body.
#[allow(clippy::too_many_arguments)]
fn loop_carried(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    depths: &[usize],
    barriers: &[u32],
    r: u16,
    top: usize,
    close: usize,
) -> bool {
    let Some(w) = refs
        .writes_of(r)
        .iter()
        .map(|&k| k as usize)
        .filter(|&k| k >= top && k < close)
        .find(|&k| ops[k].writes_all_lanes())
    else {
        return true;
    };
    if refs.read_within(r, top, w) {
        return true;
    }
    let inside = barriers.get(w).copied().unwrap_or(0);
    let plain = depths.get(w).copied() == depths.get(top).copied().map(|d| d + 1)
        && inside == barriers.get(top + 1).copied().unwrap_or(0);
    if plain {
        return false;
    }
    !reads_follow_write(refs, blocks, barriers, r, w, close)
}

/// True when every read of `r` in `w + 1..close` shares the straight-line block of the unmasked
/// write `w`, with no branch or lane retirement between them, so each read observes the value `w`
/// produced in the same iteration.
fn reads_follow_write(
    refs: &RegRefs,
    blocks: &[u32],
    barriers: &[u32],
    r: u16,
    w: usize,
    close: usize,
) -> bool {
    let block = blocks.get(w).copied();
    let after = barriers.get(w + 1).copied().unwrap_or(0);
    for &u in refs.reads_of(r) {
        let u = u as usize;
        if u <= w || u >= close {
            continue;
        }
        if blocks.get(u).copied() != block {
            return false;
        }
        if barriers.get(u + 1).copied().unwrap_or(0) != after {
            return false;
        }
    }
    true
}

/// Forward taint closure over a loop body: every register the converted `if`'s masked writes can
/// reach. `None` when the taint hits a cross-lane op, a register that outlives the loop, or more
/// registers than `MAX_IF_TAINT`. A worklist over `RegRefs` visits each op at most once, so the
/// cost is the closure itself rather than a rescan of the body per round.
#[allow(clippy::too_many_arguments)]
fn taint_closure(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    depths: &[usize],
    barriers: &[u32],
    inits: &[bool],
    seeds: &[u16],
    region: (usize, usize),
    body_end: usize,
) -> Option<Vec<bool>> {
    let (top, close) = region;
    if top >= close || close > ops.len() || body_end > close {
        return None;
    }
    let n = refs.len().max(inits.len());
    let mut tainted = vec![false; n];
    let mut visited = vec![false; ops.len()];
    let mut queue: Vec<u16> = Vec::with_capacity(seeds.len());
    for &r in seeds {
        if let Some(slot) = tainted.get_mut(r as usize) {
            if !*slot {
                *slot = true;
                queue.push(r);
            }
        }
    }
    let mut count = queue.len();
    while let Some(r) = queue.pop() {
        for &k in refs.reads_of(r) {
            let k = k as usize;
            if k < body_end || k >= close || visited.get(k).copied().unwrap_or(true) {
                continue;
            }
            visited[k] = true;
            let op = &ops[k];
            if is_cross_lane(op) {
                return None;
            }
            if !op.writes_all_lanes() {
                continue;
            }
            op.mark_tainted_writes(&mut tainted, &mut queue, &mut count);
            if count > MAX_IF_TAINT {
                return None;
            }
        }
    }
    for (r, &t) in tainted.iter().enumerate() {
        if !t {
            continue;
        }
        let r = r as u16;
        if inits.get(r as usize).copied().unwrap_or(false)
            || refs.read_outside(r, top, close + 1)
            || loop_carried(ops, refs, blocks, depths, barriers, r, top, close)
        {
            return None;
        }
    }
    Some(tainted)
}

/// Pure lane-wise ALU that `if_convert` may keep inside a converted block.
fn is_convertible_pure(op: Op) -> bool {
    matches!(
        op,
        Op::Mov { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::MulAdd { .. }
            | Op::Div { .. }
            | Op::Neg { .. }
            | Op::Min { .. }
            | Op::Max { .. }
            | Op::Clamp { .. }
            | Op::Abs { .. }
            | Op::Sqrt { .. }
            | Op::Rsqrt { .. }
            | Op::Floor { .. }
            | Op::Fract { .. }
            | Op::Lt { .. }
            | Op::Le { .. }
            | Op::Gt { .. }
            | Op::Ge { .. }
            | Op::Eq { .. }
            | Op::Ne { .. }
            | Op::And { .. }
            | Op::Or { .. }
            | Op::Not { .. }
            | Op::Select { .. }
            | Op::Dot3 { .. }
            | Op::Cross3 { .. }
            | Op::Norm3 { .. }
            | Op::VecMov { .. }
            | Op::VecBin { .. }
            | Op::VecBinS { .. }
            | Op::VecUn { .. }
            | Op::VecFmaddS { .. }
            | Op::VecFmadd { .. }
            | Op::VecFmsubS { .. }
            | Op::VecSelect { .. }
    )
}

/// Reserves `count` consecutive registers above the current program, if the index space allows.
fn alloc_fresh(next: &mut usize, count: usize) -> Option<u16> {
    let end = next.checked_add(count)?;
    if end > u16::MAX as usize + 1 {
        return None;
    }
    let base = *next as u16;
    *next = end;
    Some(base)
}

#[inline(never)]
fn max_reg(ops: &[Op]) -> usize {
    let mut max = 0usize;
    for op in ops {
        max = max.max(op.max_read_end()).max(op.max_write_end());
    }
    max
}

fn cmp_op(op: CmpOp, dst: u16, a: u16, b: u16) -> Op {
    match op {
        CmpOp::Lt => Op::Lt { dst, a, b },
        CmpOp::Le => Op::Le { dst, a, b },
        CmpOp::Gt => Op::Gt { dst, a, b },
        CmpOp::Ge => Op::Ge { dst, a, b },
        CmpOp::Eq => Op::Eq { dst, a, b },
        CmpOp::Ne => Op::Ne { dst, a, b },
    }
}

/// True when `r` is written by an unmasked op in the same block as `if_pc`, with no read of `r`
/// before that write inside the region, so each iteration starts it from a known value.
fn written_before(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    r: u16,
    from: usize,
    if_pc: usize,
) -> bool {
    let block = blocks.get(if_pc).copied();
    let mut first = None;
    for &k in refs.writes_of(r) {
        let k = k as usize;
        if k < from || k >= if_pc || blocks.get(k).copied() != block {
            continue;
        }
        if ops[k].writes_all_lanes() {
            first = Some(k);
            break;
        }
    }
    let Some(k) = first else { return false };
    !refs.read_within(r, from, k)
}

/// Tries to convert the `MaskPush` or `IfCmp` at `i` into branchless `Select`s, returning the
/// block's end and replacement ops.
#[allow(clippy::too_many_arguments)]
fn try_convert_if(
    ops: &[Op],
    refs: &RegRefs,
    i: usize,
    jumps_to: &[u32],
    depths: &[usize],
    barriers: &[u32],
    loop_range: Option<(usize, usize)>,
    blocks: &[u32],
    inits: &[bool],
    next_reg: &mut usize,
) -> Option<(usize, Vec<Op>)> {
    let (existing_cond, skip, compare) = match *ops.get(i)? {
        Op::MaskPush { cond, skip } => (Some(cond), skip as usize, None),
        Op::IfCmp { op, a, b, skip } => (None, skip as usize, Some((op, a, b))),
        _ => return None,
    };
    if skip <= i + 1 || skip >= ops.len() {
        return None;
    }
    // `skip` names the `MaskPop` closing an if, or the `MaskElse` of an if/else.
    let (else_at, pop_at) = match *ops.get(skip)? {
        Op::MaskPop => (None, skip),
        Op::MaskElse { skip: pop } => {
            let pop_at = pop as usize;
            if pop_at <= skip + 1
                || pop_at >= ops.len()
                || !matches!(ops.get(pop_at), Some(Op::MaskPop))
            {
                return None;
            }
            (Some(skip), pop_at)
        }
        _ => return None,
    };
    if pop_at - i > 16 {
        return None;
    }
    // Only the head may enter the then arm, only `MaskElse` the else arm, and only the else or
    // the head may name the pop.
    let (then_hi, then_jump_ok) = match else_at {
        Some(e) => (e, jumps_to.get(e).copied() == Some(1)),
        None => (pop_at, true),
    };
    if !then_jump_ok || jumps_to.get(pop_at).copied() != Some(1) {
        return None;
    }
    if jumps_to
        .get(i + 1..then_hi)
        .is_some_and(|w| w.iter().any(|&c| c != 0))
    {
        return None;
    }
    if else_at.is_some()
        && jumps_to
            .get(then_hi + 1..pop_at)
            .is_some_and(|w| w.iter().any(|&c| c != 0))
    {
        return None;
    }
    // Depth 0 is always safe; inside a bare loop it is safe when the masked destinations are
    // loop-local. Any deeper mask, or a mask frame directly enclosing it, is refused.
    let loop_bounds = match depths.get(i).copied().unwrap_or(0) {
        0 => None,
        1 => Some(loop_range?),
        _ => return None,
    };
    let mut next = *next_reg;
    let (cond, compare_op) = match compare {
        Some((op, a, b)) => {
            let dst = alloc_fresh(&mut next, 1)?;
            (dst, Some(cmp_op(op, dst, a, b)))
        }
        None => (existing_cond?, None),
    };
    // Seed the forward taint with every register the masked body writes, then prove the whole
    // closure stays inside the loop. `written_before` keeps each destination's false branch valid.
    let taint = match loop_bounds {
        Some(region) => {
            let mut seeds = Vec::new();
            for op in &ops[i + 1..pop_at] {
                op.collect_writes(&mut seeds);
            }
            Some(taint_closure(
                ops,
                refs,
                blocks,
                depths,
                barriers,
                inits,
                &seeds,
                region,
                pop_at + 1,
            )?)
        }
        None => None,
    };
    let local = |r: u16| match (loop_bounds, taint.as_ref()) {
        (Some((top, _)), Some(set)) => {
            written_before(ops, refs, blocks, r, top, i)
                && set.get(r as usize).copied().unwrap_or(false)
        }
        _ => true,
    };

    let mut block = Vec::with_capacity(pop_at - i + 1);
    if let Some(op) = compare_op {
        block.push(op);
    }
    let arms = match else_at {
        Some(e) => [(i + 1, e, false), (e + 1, pop_at, true)],
        None => [(i + 1, pop_at, false), (0, 0, false)],
    };
    for (lo, hi, in_else) in arms {
        for op in &ops[lo..hi] {
            match *op {
                Op::MaskedMov { dst, src } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let (t, f) = if in_else { (dst, src) } else { (src, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::VecMaskedMov { count, dst, src } => {
                    for k in 0..u16::from(count) {
                        let d = dst.wrapping_add(k);
                        if d == cond || !local(d) {
                            return None;
                        }
                    }
                    let (t, f) = if in_else { (dst, src) } else { (src, dst) };
                    block.push(Op::VecSelect {
                        count,
                        dst,
                        cond,
                        t,
                        f,
                    });
                }
                Op::MaskedAdd { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Add { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedSub { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Sub { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedMul { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Mul { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedMulAdd { dst, a, b, c } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::MulAdd { dst: tmp, a, b, c });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::VecMaskedFmaddS {
                    count,
                    dst,
                    a,
                    s,
                    c,
                } => {
                    for k in 0..u16::from(count) {
                        let d = dst.wrapping_add(k);
                        if d == cond || !local(d) {
                            return None;
                        }
                    }
                    let tmp = alloc_fresh(&mut next, usize::from(count))?;
                    block.push(Op::VecFmaddS {
                        count,
                        dst: tmp,
                        a,
                        s,
                        c,
                    });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::VecSelect {
                        count,
                        dst,
                        cond,
                        t,
                        f,
                    });
                }
                other if is_convertible_pure(other) => {
                    let mut writes = SmallRegs::new();
                    writes.collect_from(&other, true);
                    let fresh = !writes
                        .iter()
                        .any(|r| r == cond || refs.read_outside(r, i, pop_at + 1));
                    if !fresh {
                        return None;
                    }
                    block.push(other);
                }
                _ => return None,
            }
        }
    }
    if block.len() > pop_at - i + 1 {
        return None;
    }
    *next_reg = next;
    Some((pop_at, block))
}

/// Converts a tiny `if` whose body only writes fresh temps and mask-merges registers into
/// branchless `Select`s, handling both `MaskPush` and fused `IfCmp` forms. Returns `None` when no
/// such head exists, so a branch-free shader keeps its op vector and skips the dataflow indexes.
#[inline(never)]
fn if_convert(
    ops: &[Op],
    next_reg: &mut usize,
    inits: &[bool],
    loops: bool,
    refs: &mut RegRefs,
) -> Option<Box<Vec<Op>>> {
    if !has_if_head(ops) {
        return None;
    }
    let jumps_to = jump_target_counts(ops);
    let depths = mask_depths(ops);
    let barriers = barrier_counts(ops);
    // Loop bodies are converted after vectorization so their masked moves coalesce first.
    let loop_ranges = if loops {
        innermost_loops(ops)
    } else {
        vec![None; ops.len()]
    };
    let blocks = block_ids(ops);
    refs.rebuild(ops, max_reg(ops).max(inits.len()));
    let refs = &*refs;
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some((i_end, block)) = try_convert_if(
            ops,
            refs,
            i,
            &jumps_to,
            &depths,
            &barriers,
            loop_ranges[i],
            &blocks,
            inits,
            next_reg,
        ) {
            for slot in &mut remap[i + 1..i_end] {
                *slot = out.len() as u32;
            }
            out.extend(block);
            remap[i_end] = out.len() as u32;
            i = i_end + 1;
            continue;
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    Some(Box::new(out))
}

/// True when `ops` holds a `MaskPush` or `IfCmp`, the only heads `if_convert` can rewrite.
fn has_if_head(ops: &[Op]) -> bool {
    ops.iter()
        .any(|op| matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. }))
}

/// Runs `if_convert` until a pass converts nothing, so chained `if`s become one straight block
/// (each converted `if` drops the control op that kept the next one in a separate block).
#[inline(never)]
fn if_convert_fixpoint(
    ops: &[Op],
    next_reg: &mut usize,
    inits: &[bool],
    refs: &mut RegRefs,
) -> Option<Vec<Op>> {
    let mut current = *if_convert(ops, next_reg, inits, true, refs)?;
    for _ in 0..7 {
        let before = branch_heads(&current);
        let Some(next) = if_convert(&current, next_reg, inits, true, refs) else {
            break;
        };
        current = *next;
        if branch_heads(&current) == before {
            break;
        }
    }
    Some(current)
}

fn branch_heads(ops: &[Op]) -> usize {
    let mut count = 0;
    for op in ops {
        count += usize::from(matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. }));
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
    }
    count
}

/// Constant bit patterns of every register the per-invocation ops never write, plus the
/// `setup_ops` copies of them, so a pass can treat them as draw constants.
fn immutable_consts(shader: &CompiledShader) -> RegMap<u32> {
    let mut written = vec![false; shader.num_regs];
    for op in &shader.ops {
        mark_writes(op, &mut written, true);
    }
    dense_reg_values(shader, &written)
}

/// Highest `Mul` count a `Pow` chain may expand to: every integer exponent in `2..=128` fits
/// (127 needs 12), and one `Pow` dispatch evaluates a `log2` and an `exp2` polynomial per quad.
const MAX_POW_MULS: u32 = 12;

/// `Mul` count of a left-to-right square-and-multiply chain for `n >= 2`.
fn pow_mul_count(n: u32) -> u32 {
    (31 - n.leading_zeros()) + (n.count_ones() - 1)
}

/// Square-and-multiply chain for `x^n`, or `None` when `n` is not a cheap exact integer. `dst`
/// only receives the last `Mul`, so `dst == a` never clobbers the operand before its final read.
/// `pow` is undefined for `x < 0` in GLSL ES, and for `x >= 0` this matches it up to rounding
/// while dropping the `log2`/`exp2` pair (and the `log2(0)` clamp) entirely.
fn pow_chain(exp: f32, dst: u16, a: u16, next: &mut usize) -> Option<Vec<Op>> {
    if !exp.is_finite() || !(2.0..=128.0).contains(&exp) || exp.fract() != 0.0 {
        return None;
    }
    let n = exp as u32;
    if n < 2 || pow_mul_count(n) > MAX_POW_MULS {
        return None;
    }
    let total = pow_mul_count(n) as usize;
    let mut chain = Vec::with_capacity(total);
    let mut acc = a;
    let mut emitted = 0usize;
    for k in (0..31 - n.leading_zeros()).rev() {
        let dest = if emitted + 1 == total {
            dst
        } else {
            alloc_fresh(next, 1)?
        };
        chain.push(Op::Mul {
            dst: dest,
            a: acc,
            b: acc,
        });
        acc = dest;
        emitted += 1;
        if n & (1 << k) != 0 {
            let dest = if emitted + 1 == total {
                dst
            } else {
                alloc_fresh(next, 1)?
            };
            chain.push(Op::Mul {
                dst: dest,
                a: acc,
                b: a,
            });
            acc = dest;
            emitted += 1;
        }
    }
    (emitted == total).then_some(chain)
}

/// Positive magnitude of a negative integer exponent that folds to `(1 / x)^n`, else `None`.
fn neg_pow_magnitude(exp: f32) -> Option<u32> {
    if !exp.is_finite() || exp.fract() != 0.0 || !(-128.0..=-1.0).contains(&exp) {
        return None;
    }
    Some((-exp) as u32)
}

/// `pow(x, -n)` for `1 <= n <= 128`, as `(1 / x)^n`. Reciprocating first keeps the chain from
/// overflowing where the result is still representable (`pow(2.0, -128.0)` is `2^-128`), and
/// `1 / 0` is `+inf`, so `x == 0` saturates to `+inf` exactly as IEEE `pow` does.
fn pow_neg_chain(n: u32, dst: u16, a: u16, one: u16, next: &mut usize) -> Option<Vec<Op>> {
    if n == 1 {
        return Some(vec![Op::Div { dst, a: one, b: a }]);
    }
    let mut trial = *next;
    let recip = alloc_fresh(&mut trial, 1)?;
    let mut chain = pow_chain(n as f32, dst, recip, &mut trial)?;
    chain.insert(
        0,
        Op::Div {
            dst: recip,
            a: one,
            b: a,
        },
    );
    *next = trial;
    Some(chain)
}

/// `(n, negative)` where `exp` is `±(n + 0.5)` with `1 <= n <= 127`, else `None`. Doubling a
/// half-integer is exact, so the odd-integer test is exact for every `f32` in range.
fn half_pow_magnitude(exp: f32) -> Option<(u32, bool)> {
    let twice = exp * 2.0;
    if !twice.is_finite() || twice.fract() != 0.0 || !(-127.0..=255.0).contains(&twice) {
        return None;
    }
    let twice = twice as i32;
    if twice % 2 == 0 {
        return None;
    }
    let n = (twice.unsigned_abs() - 1) / 2;
    (n >= 1).then_some((n, twice < 0))
}

/// `pow(x, ±(n + 0.5))` for `1 <= n <= 127`: the exact integer `Mul` chain for `x^n` times one
/// `Sqrt`, or `Rsqrt` after reciprocating, so `pow(1e3, -14.5)` cannot overflow `x^n` first.
/// `dst` only receives the last op. Returns the chain and the `1.0` register it had to make.
fn pow_half_chain(
    n: u32,
    negative: bool,
    dst: u16,
    a: u16,
    one: Option<u16>,
    next: &mut usize,
) -> Option<(Vec<Op>, Option<u16>)> {
    let mut trial = *next;
    let mut chain = Vec::with_capacity(4 + pow_mul_count(n) as usize);
    let mut created = None;
    let mut base = a;
    if negative {
        let one = match one {
            Some(reg) => reg,
            None => {
                let reg = alloc_fresh(&mut trial, 1)?;
                created = Some(reg);
                reg
            }
        };
        let recip = alloc_fresh(&mut trial, 1)?;
        chain.push(Op::Div {
            dst: recip,
            a: one,
            b: a,
        });
        base = recip;
    }
    let mut acc = base;
    if n >= 2 {
        let int = alloc_fresh(&mut trial, 1)?;
        chain.extend(pow_chain(n as f32, int, base, &mut trial)?);
        acc = int;
    }
    let root = alloc_fresh(&mut trial, 1)?;
    if negative {
        chain.push(Op::Rsqrt { dst: root, src: a });
    } else {
        chain.push(Op::Sqrt { dst: root, src: a });
    }
    chain.push(Op::Mul {
        dst,
        a: acc,
        b: root,
    });
    *next = trial;
    Some((chain, created))
}

/// The register holding `1.0`, materializing the constant the first time an exponent needs it.
fn one_const(
    one_reg: &mut Option<u16>,
    created: &mut Vec<(u16, f32)>,
    next: &mut usize,
) -> Option<u16> {
    if let Some(r) = *one_reg {
        return Some(r);
    }
    let r = alloc_fresh(next, 1)?;
    created.push((r, 1.0));
    *one_reg = Some(r);
    Some(r)
}

/// Replaces `Pow` with a draw-constant exponent by its cheapest exact form, so Phong shininess
/// and Schlick `pow(x, 5.0)` stop paying the per-quad transcendental. Runs after copy propagation
/// so a negative literal's `Neg` of a constant has already resolved to the constant register.
/// Returns whether it rewrote anything, so the caller can re-run the peephole over the new ops.
#[inline(never)]
fn reduce_const_pow(shader: &mut CompiledShader) -> bool {
    // A shader with no `Pow` has nothing to rewrite, so the constant table is not worth building.
    if !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })) {
        return false;
    }
    let known = immutable_consts(shader);
    if known.is_empty() {
        return false;
    }
    let mut one_reg = known
        .iter()
        .find(|(_, bits)| *bits == 1.0f32.to_bits())
        .map(|(r, _)| r);
    let mut next = shader.num_regs;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut out: Vec<Op> = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut changed = false;
    for (i, op) in shader.ops.iter().enumerate() {
        remap[i] = out.len() as u32;
        let Op::Pow { dst, a, b } = *op else {
            out.push(*op);
            continue;
        };
        let Some(bits) = known.get(b) else {
            out.push(*op);
            continue;
        };
        let exp = f32::from_bits(bits);
        if exp == 0.0 {
            let Some(src) = one_const(&mut one_reg, &mut created, &mut next) else {
                out.push(*op);
                continue;
            };
            out.push(Op::Mov { dst, src });
            changed = true;
        } else if exp == 1.0 {
            out.push(Op::Mov { dst, src: a });
            changed = true;
        } else if exp == 0.5 {
            out.push(Op::Sqrt { dst, src: a });
            changed = true;
        } else if exp == -0.5 {
            out.push(Op::Rsqrt { dst, src: a });
            changed = true;
        } else if exp == 0.25 {
            let mut trial = next;
            let Some(first) = alloc_fresh(&mut trial, 1) else {
                out.push(*op);
                continue;
            };
            out.push(Op::Sqrt { dst: first, src: a });
            out.push(Op::Sqrt { dst, src: first });
            next = trial;
            changed = true;
        } else if let Some((n, negative)) = half_pow_magnitude(exp) {
            let mut trial = next;
            let one = if negative { one_reg } else { None };
            match pow_half_chain(n, negative, dst, a, one, &mut trial) {
                Some((chain, materialized)) => {
                    out.extend(chain);
                    if let Some(reg) = materialized {
                        created.push((reg, 1.0));
                        one_reg = Some(reg);
                    }
                    next = trial;
                    changed = true;
                }
                None => out.push(*op),
            }
        } else if let Some(mag) = neg_pow_magnitude(exp) {
            let Some(one) = one_const(&mut one_reg, &mut created, &mut next) else {
                out.push(*op);
                continue;
            };
            match pow_neg_chain(mag, dst, a, one, &mut next) {
                Some(chain) => {
                    out.extend(chain);
                    changed = true;
                }
                None => out.push(*op),
            }
        } else {
            match pow_chain(exp, dst, a, &mut next) {
                Some(chain) => {
                    out.extend(chain);
                    changed = true;
                }
                None => out.push(*op),
            }
        }
    }
    if !changed {
        return false;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    shader.num_regs = next;
    shader.const_inits.append(&mut created);
    true
}

/// Destination slot and width of a pure-ALU op an exit tail may hoist onto fresh registers.
fn tail_alu_dst(op: &mut Op) -> Option<(&mut u16, u16)> {
    match op {
        Op::Mov { dst, .. }
        | Op::Add { dst, .. }
        | Op::Sub { dst, .. }
        | Op::Mul { dst, .. }
        | Op::MulAdd { dst, .. }
        | Op::Div { dst, .. }
        | Op::Mod { dst, .. }
        | Op::FloorMod { dst, .. }
        | Op::Neg { dst, .. }
        | Op::Min { dst, .. }
        | Op::Max { dst, .. }
        | Op::Clamp { dst, .. }
        | Op::Abs { dst, .. }
        | Op::Sqrt { dst, .. }
        | Op::Rsqrt { dst, .. }
        | Op::Floor { dst, .. }
        | Op::Fract { dst, .. }
        | Op::Exp2 { dst, .. }
        | Op::Log2 { dst, .. }
        | Op::Lt { dst, .. }
        | Op::Le { dst, .. }
        | Op::Gt { dst, .. }
        | Op::Ge { dst, .. }
        | Op::Eq { dst, .. }
        | Op::Ne { dst, .. }
        | Op::And { dst, .. }
        | Op::Or { dst, .. }
        | Op::Not { dst, .. }
        | Op::Select { dst, .. }
        | Op::Dot3 { dst, .. } => Some((dst, 1)),
        Op::VecMov { count, dst, .. }
        | Op::VecBin { count, dst, .. }
        | Op::VecBinS { count, dst, .. }
        | Op::VecUn { count, dst, .. }
        | Op::VecFmaddS { count, dst, .. }
        | Op::VecFmadd { count, dst, .. }
        | Op::VecFmsubS { count, dst, .. }
        | Op::VecSelect { count, dst, .. } => Some((dst, u16::from(*count))),
        _ => None,
    }
}

/// True when `op` reads a register in `blocked` that `env` does not remap.
#[inline(never)]
fn reads_blocked(op: &Op, blocked: &[u16], env: &RegMap<u16>) -> bool {
    blocked.iter().any(|&r| !env.contains(r) && op.reads_reg(r))
}

/// Rewrites one arm of an exit tail: pure ALU ops move onto fresh registers so the two arms never
/// clobber each other, and masked moves are recorded instead of executed. `blocked` holds the
/// registers the other arm wrote, which this arm must not read through its own environment.
fn rewrite_tail_branch(
    branch: &[Op],
    env: &mut RegMap<u16>,
    masked: &mut RegMap<u16>,
    alu: &mut Vec<u16>,
    blocked: &[u16],
    next: &mut usize,
) -> Option<Vec<Op>> {
    let mut out = Vec::with_capacity(branch.len());
    for &op in branch {
        match op {
            Op::MaskedMov { dst, src } => {
                let value = env.get(src).unwrap_or(src);
                masked.insert(dst, value);
                env.insert(dst, value);
            }
            Op::VecMaskedMov { count, dst, src } => {
                for k in 0..u16::from(count) {
                    let (d, s) = (dst.wrapping_add(k), src.wrapping_add(k));
                    let value = env.get(s).unwrap_or(s);
                    masked.insert(d, value);
                    env.insert(d, value);
                }
            }
            _ => {
                let mut renamed = op;
                if reads_blocked(&renamed, blocked, env) {
                    return None;
                }
                let (old_dst, width) = {
                    let (dst, width) = tail_alu_dst(&mut renamed)?;
                    (*dst, width)
                };
                {
                    let mut state = ScalarReadState::new(ScalarReadMap::Regs(&*env));
                    renamed.for_each_scalar_read_mut(&mut state);
                }
                renamed.for_each_read_range_mut(|base, _| {
                    if let Some(value) = env.get(*base) {
                        *base = value;
                    }
                });
                let fresh = alloc_fresh(next, usize::from(width))?;
                if let Some((dst, _)) = tail_alu_dst(&mut renamed) {
                    *dst = fresh;
                }
                for k in 0..width {
                    alu.push(old_dst.wrapping_add(k));
                    env.insert(old_dst.wrapping_add(k), fresh.wrapping_add(k));
                }
                out.push(renamed);
            }
        }
    }
    Some(out)
}

/// True when every write to `flag` before `at` stores a constant `1.0`, so the flag holds in every
/// lane there and the fall-through arm of an exit tail matches a plain `Select`.
#[inline(never)]
fn flag_always_one(ops: &[Op], at: usize, flag: u16, consts: &RegMap<u32>) -> bool {
    let mut seen = false;
    for op in &ops[..at] {
        if !op.writes_reg(flag) {
            continue;
        }
        match *op {
            Op::Mov { dst, src } if dst == flag => match consts.get(src) {
                Some(bits) if f32::from_bits(bits) == 1.0 => seen = true,
                _ => return false,
            },
            _ => return false,
        }
    }
    seen
}

/// True when `r` is a draw constant with exactly the bits of `0.0`.
fn is_zero_const(r: u16, consts: &RegMap<u32>) -> bool {
    consts.get(r) == Some(0)
}

/// Fuses the `if (c) <tail>; return a; return b;` an inlined function ends in into branchless
/// `Select`s. `EndIfExit` gates the fall-through on the function's still-running flag, so the
/// whole window sits at one mask depth and both arms are pure ALU over dead temporaries.
/// Returns `None` when no `MaskPush`/`IfCmp` head or no `EndIfExit` gate exists.
#[inline(never)]
fn if_convert_exit_tails(
    ops: &[Op],
    next_reg: &mut usize,
    consts: &RegMap<u32>,
) -> Option<Vec<Op>> {
    if !has_if_head(ops) || !ops.iter().any(|op| matches!(op, Op::EndIfExit { .. })) {
        return None;
    }
    let targets = jump_target_counts(ops);
    let depths = mask_depths(ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    // Mask frames on the current push chain, with the register each frame's mask is a subset of.
    let mut frames: Vec<Option<u16>> = Vec::new();
    let mut loops = 0usize;
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some((i_end, block)) =
            try_convert_exit_tail(ops, i, &targets, &depths, &frames, loops, consts, next_reg)
        {
            for slot in &mut remap[i + 1..i_end] {
                *slot = out.len() as u32;
            }
            out.extend(block);
            remap[i_end] = out.len() as u32;
            i = i_end + 1;
            continue;
        }
        match ops[i] {
            Op::MaskPush { cond, .. } => frames.push(Some(cond)),
            Op::ExitIf { flag, .. } | Op::ExitIfCmp { flag, .. } => frames.push(Some(flag)),
            Op::LoopLtAnd { flag, .. } => {
                frames.push(Some(flag));
                loops += 1;
            }
            Op::IfCmp { .. } => frames.push(None),
            Op::LoopPush { .. } | Op::LoopLt { .. } => {
                frames.push(None);
                loops += 1;
            }
            Op::MaskPop => {
                frames.pop();
            }
            Op::LoopEnd { .. } => {
                frames.pop();
                loops = loops.saturating_sub(1);
            }
            _ => {}
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    Some(out)
}

/// Converts the `if`/`EndIfExit`/`MaskPop` window at `i` into branchless `Select`s.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn try_convert_exit_tail(
    ops: &[Op],
    i: usize,
    targets: &[u32],
    depths: &[usize],
    frames: &[Option<u16>],
    loops: usize,
    consts: &RegMap<u32>,
    next_reg: &mut usize,
) -> Option<(usize, Vec<Op>)> {
    let (cond_reg, compare, e) = match *ops.get(i)? {
        Op::MaskPush { cond, skip } => (Some(cond), None, skip as usize),
        Op::IfCmp { op, a, b, skip } => (None, Some((op, a, b)), skip as usize),
        _ => return None,
    };
    if e <= i + 1 || e >= ops.len() {
        return None;
    }
    let Op::EndIfExit { flag, skip: p } = *ops.get(e)? else {
        return None;
    };
    let p = p as usize;
    if p <= e || p >= ops.len() || !matches!(ops.get(p), Some(Op::MaskPop)) {
        return None;
    }
    if e - i - 1 > 16 || p - e - 1 > 16 {
        return None;
    }
    // Only the push may name the `EndIfExit`, and only the `EndIfExit` may name the pop.
    if targets[i + 1..e].iter().any(|&c| c != 0) || targets[e] != 1 {
        return None;
    }
    if targets[e + 1..p].iter().any(|&c| c != 0) || targets[p] != 1 {
        return None;
    }
    // The fall-through arm runs where the flag is still set, so a plain `Select` over the whole
    // enclosing mask must agree with it. An enclosing gate on the flag proves it directly; at the
    // top level the flag's every prior write is the function's constant `1.0` seed.
    if !frames.contains(&Some(flag)) && (loops > 0 || !flag_always_one(ops, i, flag, consts)) {
        return None;
    }

    let mut next = *next_reg;
    let bound = max_reg(ops).max(next);
    let mut then_env = RegMap::new(bound);
    let mut else_env = RegMap::new(bound);
    let mut then_masked = RegMap::new(bound);
    let mut else_masked = RegMap::new(bound);
    let (mut then_alu, mut else_alu) = (Vec::new(), Vec::new());
    let then_ops = rewrite_tail_branch(
        &ops[i + 1..e],
        &mut then_env,
        &mut then_masked,
        &mut then_alu,
        &[],
        &mut next,
    )?;
    let else_ops = rewrite_tail_branch(
        &ops[e + 1..p],
        &mut else_env,
        &mut else_masked,
        &mut else_alu,
        &then_alu,
        &mut next,
    )?;
    if then_alu.contains(&flag) || else_alu.contains(&flag) {
        return None;
    }
    if then_masked
        .get(flag)
        .is_some_and(|v| !is_zero_const(v, consts))
    {
        return None;
    }
    if else_masked
        .get(flag)
        .is_some_and(|v| !is_zero_const(v, consts))
    {
        return None;
    }
    // A hoisted arm output no longer exists in its original register, so anything outside the
    // window that reads it would observe the pre-window value instead.
    let mut outside = vec![false; max_reg(ops)];
    if loops == 0 {
        for op in &ops[p + 1..] {
            mark_reads(op, &mut outside, true);
        }
    } else {
        for (j, op) in ops.iter().enumerate() {
            if j < i || j > p {
                mark_reads(op, &mut outside, true);
            }
        }
    }
    if then_alu
        .iter()
        .chain(&else_alu)
        .any(|r| outside.get(*r as usize).copied().unwrap_or(false))
    {
        return None;
    }

    let mut block: Vec<Op> = Vec::with_capacity(then_ops.len() + else_ops.len() + 8);
    let cond = match compare {
        Some((op, a, b)) => {
            let c = alloc_fresh(&mut next, 1)?;
            block.push(cmp_op(op, c, a, b));
            c
        }
        None => {
            let c = cond_reg?;
            if then_masked.contains(c) || else_masked.contains(c) {
                return None;
            }
            c
        }
    };
    block.extend(then_ops);
    block.extend(else_ops);
    let mut pairs: Vec<(u16, u16, u16)> = Vec::new();
    let mut dsts: Vec<u16> = then_masked
        .iter()
        .map(|(r, _)| r)
        .chain(else_masked.iter().map(|(r, _)| r))
        .collect();
    dsts.sort_unstable();
    dsts.dedup();
    for r in dsts.into_iter().filter(|&r| r != flag) {
        let t = then_masked.get(r).unwrap_or(r);
        let f = else_masked.get(r).unwrap_or(r);
        if t != r || f != r {
            pairs.push((r, t, f));
        }
    }
    // A hoisted arm output no longer exists in its own register, so an arm that reads it would
    // merge the pre-window value instead of the tail's.
    if pairs.iter().any(|&(_, t, f)| {
        then_alu.contains(&t)
            || else_alu.contains(&t)
            || then_alu.contains(&f)
            || else_alu.contains(&f)
    }) {
        return None;
    }
    // Inside a mask the merged value lands in a fresh run first, so the selects pack into one
    // `VecSelect` and the merges into one `VecMaskedMov`; inactive outer lanes stay untouched.
    if depths.get(i).copied().unwrap_or(0) == 0 {
        for &(r, t, f) in &pairs {
            block.push(Op::Select { dst: r, cond, t, f });
        }
    } else if !pairs.is_empty() {
        let base = alloc_fresh(&mut next, pairs.len())?;
        for (k, &(_, t, f)) in pairs.iter().enumerate() {
            block.push(Op::Select {
                dst: base.wrapping_add(k as u16),
                cond,
                t,
                f,
            });
        }
        for (k, &(r, _, _)) in pairs.iter().enumerate() {
            block.push(Op::MaskedMov {
                dst: r,
                src: base.wrapping_add(k as u16),
            });
        }
    }
    if outside.get(flag as usize).copied().unwrap_or(false) {
        match else_masked.get(flag) {
            Some(src) => block.push(Op::MaskedMov { dst: flag, src }),
            None => block.push(Op::MaskedClearIf { dst: flag, cond }),
        }
    }
    *next_reg = next;
    Some((p, block))
}

/// Buffers the passes reuse across one compile. Each pass resets the buffer it borrows, so a
/// shader that runs thirty passes allocates one register-sized table instead of thirty and
/// `dlmalloc` keeps fewer freed chunks live in the wasm heap.
#[derive(Default)]
struct Scratch {
    alias: AliasTable,
    ver: Vec<u32>,
    refs: RegRefs,
    /// Index tables the final lowering passes reuse, so a shader pays no fresh allocation for them.
    targets: Vec<bool>,
    control: Vec<bool>,
    leader: Vec<bool>,
    block_of: Vec<usize>,
    blocks: Vec<(usize, usize)>,
    ok: Vec<bool>,
    spans: Vec<(usize, usize)>,
    remap: Vec<u32>,
    reads: Vec<u32>,
    write_counts: Vec<u32>,
    cse: FxHashMap<CseKey, CseEntry>,
    /// Copy propagation's write list and the branch sweep's per-register tables. A sweep over a
    /// few thousand ops rebuilds these once per pass, so a fresh zeroed `Vec` per pass costs more
    /// than the work the table is for.
    writes_buf: Vec<u16>,
    written: Vec<bool>,
    immutable: RegMap<u32>,
    overrides: RegMap<Option<u32>>,
    /// Registers the branch sweep currently holds an override for, so a block boundary resets
    /// only those instead of filling the whole register-sized table.
    touched: Vec<u16>,
    branches: Vec<ConstantBranch>,
    const_fold: ConstFold,
    /// Constant-tuple canonicalization tables, reused across its three calls per compile.
    const_preferred: FxHashMap<ConstTuple, u16>,
    const_seen: FxHashSet<ConstTuple>,
    const_protected: FxHashSet<ConstTuple>,
    const_canonical: FxHashMap<ConstTuple, u16>,
    const_scalar_preferred: FxHashMap<u32, u16>,
    const_scalar_canonical: FxHashMap<u32, u16>,
    const_keys: Vec<ConstTuple>,
    const_placed: Vec<(u16, ConstTuple)>,
    const_created: Vec<(u16, f32)>,
}

/// Ops a `UniformSpan` may batch: pure, lane-wise ALU/math with no side effects. Control flow,
/// loads, samples, derivatives and masked writes are excluded by construction.
fn span_op_eligible(op: &Op) -> bool {
    matches!(
        op,
        Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::Div { .. }
            | Op::MulAdd { .. }
            | Op::Min { .. }
            | Op::Max { .. }
            | Op::Mov { .. }
            | Op::Neg { .. }
            | Op::Abs { .. }
            | Op::Floor { .. }
            | Op::Fract { .. }
            | Op::Sqrt { .. }
            | Op::Rsqrt { .. }
            | Op::Sin { .. }
            | Op::Cos { .. }
            | Op::SinCos { .. }
            | Op::Exp { .. }
            | Op::Exp2 { .. }
            | Op::Log { .. }
            | Op::Log2 { .. }
            | Op::Pow { .. }
            | Op::VecMov { .. }
            | Op::VecBin { .. }
            | Op::VecBinS { .. }
            | Op::VecUn { .. }
            | Op::VecFmadd { .. }
            | Op::VecFmaddS { .. }
            | Op::VecFmsubS { .. }
            | Op::VecMixS { .. }
            | Op::VecClampS { .. }
            | Op::Dot3 { .. }
            | Op::LoadConst { .. }
            | Op::Lt { .. }
            | Op::Le { .. }
            | Op::Gt { .. }
            | Op::Ge { .. }
            | Op::Eq { .. }
            | Op::Ne { .. }
    )
}

/// Ops that keep a register uniform when every input is uniform; a superset of the span set.
/// Masked forms qualify only under a uniform mask (the VM guards the scalar path on an all-live
/// batch), where they write every lane or none.
fn uniform_preserving(op: &Op) -> bool {
    span_op_eligible(op)
        || matches!(
            op,
            Op::Select { .. }
                | Op::MaskedMov { .. }
                | Op::MaskedAdd { .. }
                | Op::MaskedSub { .. }
                | Op::MaskedMul { .. }
                | Op::MaskedMulAdd { .. }
                | Op::MaskedClearIf { .. }
        )
}

/// True when a masked write keeps the destination uniform: the old value must be uniform too.
fn masked_reads_dst(op: &Op) -> bool {
    matches!(
        op,
        Op::MaskedMov { .. }
            | Op::MaskedAdd { .. }
            | Op::MaskedSub { .. }
            | Op::MaskedMul { .. }
            | Op::MaskedMulAdd { .. }
            | Op::MaskedClearIf { .. }
    )
}

/// Uniformity of the enclosing branch stack, packed one bit per mask depth: bit `d` is set when
/// every branch/loop condition up to depth `d` is uniform across the 16 lanes.
#[derive(Clone, Copy)]
struct UniformBranch {
    mask: u128,
    depth: u8,
}

impl UniformBranch {
    const ENTRY: Self = Self { mask: 1, depth: 1 };

    #[inline(always)]
    fn top(&self) -> bool {
        self.depth == 0 || (self.mask >> (self.depth - 1)) & 1 != 0
    }

    #[inline(always)]
    fn push(&mut self, uniform: bool) {
        let d = u32::from(self.depth);
        let bit = u128::from(uniform);
        self.mask = (self.mask & !(1u128 << d)) | (bit << d);
        self.depth += 1;
    }

    #[inline(always)]
    fn pop(&mut self) {
        if self.depth > 1 {
            self.depth -= 1;
            self.mask &= !(1u128 << self.depth);
        }
    }
}

/// Advances the uniformity state over `ops`, writing each op's span eligibility into `ok`.
fn uniform_scan(
    ops: &[Op],
    regs: &mut [bool],
    branch: &mut UniformBranch,
    mut ok: Option<&mut [bool]>,
) {
    for (i, op) in ops.iter().enumerate() {
        let parent = branch.top();
        match op {
            Op::MaskPush { cond, .. } | Op::LoopPush { cond, .. } => {
                let uniform = regs.get(*cond as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::IfCmp { a, b, .. } | Op::LoopLt { a, b, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            // The exit gates also AND a running flag, so a non-uniform flag taints the mask.
            Op::ExitIf { cond, flag, .. } => {
                let uniform = regs.get(*cond as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::ExitIfCmp { a, b, flag, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::LoopLtAnd { a, b, flag, .. } => {
                let uniform = regs.get(*a as usize).copied().unwrap_or(false)
                    && regs.get(*b as usize).copied().unwrap_or(false)
                    && regs.get(*flag as usize).copied().unwrap_or(false);
                branch.push(parent && uniform);
            }
            Op::MaskElse { .. } => {}
            Op::MaskPop | Op::LoopEnd { .. } if branch.depth > 1 => {
                branch.pop();
            }
            _ => {}
        }
        if let Some(slot) = ok.as_deref_mut() {
            slot[i] = branch.top() && span_op_eligible(op) && op.all_reads_in(regs);
        }
        let keep = branch.top() && uniform_preserving(op) && op.all_reads_in(regs) && {
            if masked_reads_dst(op) {
                let mut writes = SmallRegs::new();
                writes.collect_from(op, true);
                let uniform = writes
                    .iter()
                    .all(|r| regs.get(r as usize).copied().unwrap_or(false));
                uniform
            } else {
                true
            }
        };
        op.mark_writes_into(regs, keep);
    }
}

/// Inserts `Op::UniformSpan` over maximal runs of `>= 3` statically uniform ALU/math ops inside a
/// loop body. The pass runs after allocation and vectorization, so no later pass moves the ops.
#[inline(never)]
fn emit_uniform_spans(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let len = shader.ops.len();
    if len < 4 || shader.num_regs == 0 {
        return;
    }
    // Spans only pay off inside a loop body; a straight-line shader skips the dataflow entirely.
    if !shader.ops.iter().any(|op| {
        matches!(
            op,
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. }
        )
    }) {
        return;
    }
    // 1. Leaders and blocks, so the uniformity state can be solved per program point.
    let leader = &mut scratch.leader;
    leader.clear();
    leader.resize(len + 1, false);
    leader[0] = true;
    for (i, op) in shader.ops.iter().enumerate() {
        if let Some(t) = op.jump_target() {
            if (t as usize) < len {
                leader[t as usize] = true;
            }
            if i + 1 < len {
                leader[i + 1] = true;
            }
        }
        if matches!(op, Op::ReturnVec4 { .. }) && i + 1 < len {
            leader[i + 1] = true;
        }
    }
    let block_of = &mut scratch.block_of;
    block_of.clear();
    block_of.resize(len, 0);
    let blocks = &mut scratch.blocks;
    blocks.clear();
    let mut i = 0;
    while i < len {
        let start = i;
        let mut end = i + 1;
        while end < len && !leader[end] {
            end += 1;
        }
        for slot in &mut block_of[start..end] {
            *slot = blocks.len();
        }
        blocks.push((start, end));
        i = end;
    }

    // 2. Greatest fixed point: constants, uniforms and setup outputs start uniform; every write
    //    that is not a uniform-preserving op over uniform reads under uniform conditions clears it.
    let words = shader.num_regs.div_ceil(64);
    let mut regs = vec![false; shader.num_regs];
    for &(r, _) in &shader.const_inits {
        set_flag(&mut regs, r, true);
    }
    for &(r, _) in &shader.uniform_inits {
        set_flag(&mut regs, r, true);
    }
    for op in &shader.setup_ops {
        mark_writes(op, &mut regs, true);
    }
    let mut states = vec![0u64; blocks.len() * words];
    let mut branch_masks = vec![0u128; blocks.len()];
    let mut branch_depths = vec![0u8; blocks.len()];
    for (r, &uniform) in regs.iter().enumerate() {
        if uniform {
            states[r >> 6] |= 1u64 << (r & 63);
        }
    }
    branch_masks[0] = UniformBranch::ENTRY.mask;
    branch_depths[0] = UniformBranch::ENTRY.depth;
    let mut work = vec![0usize];
    let mut next_work = 0usize;
    let mut cand = vec![0u64; words];
    while next_work < work.len() {
        let b = work[next_work];
        next_work += 1;
        let base = b * words;
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = (states[base + (r >> 6)] >> (r & 63)) & 1 != 0;
        }
        let mut branch = UniformBranch {
            mask: branch_masks[b],
            depth: branch_depths[b],
        };
        let (start, end) = blocks[b];
        uniform_scan(&shader.ops[start..end], &mut regs, &mut branch, None);
        cand.fill(0);
        for (r, &uniform) in regs.iter().enumerate() {
            if uniform {
                cand[r >> 6] |= 1u64 << (r & 63);
            }
        }
        let last = shader.ops[end - 1];
        let mut succ = [None; 2];
        if let Some(t) = last.jump_target() {
            if (t as usize) < len {
                succ[0] = Some(block_of[t as usize]);
            }
            if !matches!(last, Op::Jump { .. } | Op::LoopEnd { .. }) && end < len {
                succ[1] = Some(block_of[end]);
            }
        } else if !matches!(last, Op::ReturnVec4 { .. }) && end < len {
            succ[0] = Some(block_of[end]);
        }
        for s in succ.into_iter().flatten() {
            let sbase = s * words;
            if branch_depths[s] == 0 {
                states[sbase..sbase + words].copy_from_slice(&cand);
                branch_masks[s] = branch.mask;
                branch_depths[s] = branch.depth;
                work.push(s);
                continue;
            }
            if branch_depths[s] != branch.depth {
                continue;
            }
            let mut changed = false;
            let merged_mask = branch_masks[s] & branch.mask;
            if merged_mask != branch_masks[s] {
                branch_masks[s] = merged_mask;
                changed = true;
            }
            for (w, &word) in cand.iter().enumerate() {
                let slot = &mut states[sbase + w];
                let merged = *slot & word;
                if merged != *slot {
                    *slot = merged;
                    changed = true;
                }
            }
            if changed {
                work.push(s);
            }
        }
    }

    // 3. Record which ops are uniform in their own block.
    let ok = &mut scratch.ok;
    ok.clear();
    ok.resize(len, false);
    for (b, &(start, end)) in blocks.iter().enumerate() {
        if branch_depths[b] == 0 {
            continue;
        }
        let base = b * words;
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = (states[base + (r >> 6)] >> (r & 63)) & 1 != 0;
        }
        let mut branch = UniformBranch {
            mask: branch_masks[b],
            depth: branch_depths[b],
        };
        uniform_scan(
            &shader.ops[start..end],
            &mut regs,
            &mut branch,
            Some(&mut ok[start..end]),
        );
    }

    // 4. Maximal eligible runs inside a loop body, with no jump target inside the run.
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    let targets = &scratch.targets;
    let spans = &mut scratch.spans;
    spans.clear();
    for h in 0..len {
        if !matches!(
            shader.ops[h],
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. }
        ) {
            continue;
        }
        let Some(exit) = shader.ops[h].jump_target() else {
            continue;
        };
        let exit = (exit as usize).min(len);
        let Some(end) = (h + 1..exit)
            .rev()
            .find(|&j| matches!(shader.ops[j], Op::LoopEnd { target } if target as usize == h))
        else {
            continue;
        };
        let mut at = h + 1;
        while at < end {
            if !ok[at] {
                at += 1;
                continue;
            }
            let start = at;
            while at < end && ok[at] && (at == start || !targets[at]) {
                at += 1;
            }
            if at - start >= 3 {
                spans.push((start, at - start));
            }
        }
    }
    if spans.is_empty() {
        return;
    }
    spans.sort_unstable();
    spans.dedup();

    // 5. Insert the markers, remapping every jump target onto the marker that now heads its op.
    let mut out = Vec::with_capacity(len + spans.len());
    let mut remap = std::mem::take(&mut scratch.remap);
    remap.clear();
    remap.resize(len + 1, 0);
    let mut next_span = 0;
    for (i, &op) in shader.ops.iter().enumerate() {
        remap[i] = out.len() as u32;
        if spans.get(next_span).is_some_and(|&(s, _)| s == i) {
            let (_, l) = spans[next_span];
            next_span += 1;
            out.push(Op::UniformSpan { len: l as u16 });
        }
        out.push(op);
    }
    remap[len] = out.len() as u32;
    remap_targets(&mut out, &remap);
    scratch.remap = remap;
    shader.ops = out;
}

/// True when scalar `r` is one of `base..base + count`.
#[inline(always)]
fn in_span_range(r: u16, base: u16, count: u8) -> bool {
    r >= base && u32::from(r) < u32::from(base) + u32::from(count)
}

/// True when writing `dst..dst + count` would clobber a source range before it is fully read.
/// An exact in-place `dst == src` stays safe: both loops read and write lane `k` in lockstep.
#[inline(always)]
fn dst_clobbers_src(dst: u16, src: u16, count: u8) -> bool {
    dst != src && ranges_overlap(dst, src, u16::from(count))
}

/// True when every register in `base..base + count` is read exactly once in the program.
#[inline(always)]
fn single_use(reads: &[u32], base: u16, count: u8) -> bool {
    (0..u16::from(count)).all(|k| reads.get(usize::from(base) + usize::from(k)) == Some(&1))
}

/// True when `base..base + count` is dead after `from` in its straight-line block: no read of a
/// still-live lane occurs before an all-lanes write kills it, and control flow ends the scan
/// before every lane is killed. Register reuse after allocation leaves global read counts high,
/// so a shared temp needs this local proof instead.
fn temp_dead_after(ops: &[Op], targets: &[bool], base: u16, count: u8, from: usize) -> bool {
    temp_dead_after_mask(ops, targets, base, count, from, 0)
}

/// True when no path after `from` reads a live lane of `base..base + count` before an
/// all-lanes write kills it. Unlike `temp_dead_after_mask`, this follows control-flow edges and
/// loops, so a temp reused in a later block still proves dead.
fn temp_dead_after_control(ops: &[Op], base: u16, count: u8, from: usize, dead: u32) -> bool {
    let n = u16::from(count);
    if n == 0 {
        return true;
    }
    let full = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    if dead & full == full {
        return true;
    }
    let lo = u32::from(base);
    let hi = lo + u32::from(n);
    let states = 1usize << n;
    let mut seen = vec![false; ops.len() * states];
    let mut stack = vec![(from + 1, dead & full)];
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    while let Some((pc, dead)) = stack.pop() {
        if dead == full || pc >= ops.len() {
            continue;
        }
        let slot = pc * states + dead as usize;
        if seen[slot] {
            continue;
        }
        seen[slot] = true;
        let op = &ops[pc];
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let r32 = u32::from(r);
            if r32 >= lo && r32 < hi && dead & (1 << (r32 - lo)) == 0 {
                return false;
            }
        }
        let mut next_dead = dead;
        if op.writes_all_lanes() {
            writes.clear();
            op.collect_writes(&mut writes);
            for &r in &writes {
                let r32 = u32::from(r);
                if r32 >= lo && r32 < hi {
                    next_dead |= 1 << (r32 - lo);
                }
            }
        }
        if next_dead == full {
            continue;
        }
        match *op {
            Op::Jump { target } | Op::LoopEnd { target } => {
                stack.push((target as usize, next_dead));
            }
            _ => {
                if let Some(target) = op.jump_target() {
                    stack.push((target as usize, next_dead));
                }
                if pc + 1 < ops.len() {
                    stack.push((pc + 1, next_dead));
                }
            }
        }
    }
    true
}

fn temp_dead_after_mask(
    ops: &[Op],
    targets: &[bool],
    base: u16,
    count: u8,
    from: usize,
    mut dead: u32,
) -> bool {
    let n = u16::from(count);
    if n == 0 {
        return true;
    }
    let full = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    if dead & full == full {
        return true;
    }
    let stop = (from + 1 + MAX_LOCAL_SCAN).min(ops.len());
    let len = u32::from(n);
    for k in from + 1..stop {
        if targets.get(k).copied().unwrap_or(false) {
            return false;
        }
        let op = &ops[k];
        if op.reads_in_range(base, len) {
            for lane in 0..n {
                if dead & (1 << lane) == 0 && op.reads_reg(base.wrapping_add(lane)) {
                    return false;
                }
            }
        }
        if op.is_control() || matches!(op, Op::Discard) {
            let terminal = matches!(op, Op::ReturnVec4 { .. } | Op::Discard);
            return terminal && k + 1 == ops.len();
        }
        if op.writes_all_lanes() && op.writes_in_range(base, len) {
            for lane in 0..n {
                if op.writes_reg(base.wrapping_add(lane)) {
                    dead |= 1 << lane;
                }
            }
        }
        if dead == full {
            return true;
        }
    }
    stop == ops.len()
}

/// Fuses the two-op `mix`/`clamp` lowerings into one `VecMixS`/`VecClampS`. Both are bit-identical
/// to the pair and drop a `regs[tmp]` round-trip. A clobbered temp, a partially overlapping
/// destination, or a jump into the pair fails.
#[cfg(test)]
fn fuse_mix_pair(first: Op, second: Op, reads: &[u32]) -> Option<Op> {
    fuse_mix_pair_impl(first, second, reads, None)
}

fn fuse_mix_pair_impl(
    first: Op,
    second: Op,
    reads: &[u32],
    local_dead: Option<(&[Op], &[bool], usize)>,
) -> Option<Op> {
    let temp_unused = |tmp: u16, count: u8| {
        if single_use(reads, tmp, count) {
            return true;
        }
        let n = u16::from(count);
        let mut dead = 0u32;
        for lane in 0..n {
            if reads.get(usize::from(tmp) + usize::from(lane)) == Some(&1) {
                dead |= 1 << lane;
            }
        }
        local_dead.is_some_and(|(ops, targets, second_index)| {
            temp_dead_after_mask(ops, targets, tmp, count, second_index, dead)
                || temp_dead_after_control(ops, tmp, count, second_index, dead)
        })
    };
    match (first, second) {
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count,
                dst: tmp,
                a: b_src,
                b: a_src,
            },
            Op::VecFmaddS {
                count: n,
                dst,
                a: ta,
                s: t,
                c,
            },
        ) if count == n && ta == tmp && c == a_src => {
            if ranges_overlap(tmp, a_src, u16::from(count))
                || ranges_overlap(tmp, b_src, u16::from(count))
                || in_span_range(t, tmp, count)
                || !temp_unused(tmp, count)
                || dst_clobbers_src(dst, a_src, count)
                || dst_clobbers_src(dst, b_src, count)
                || in_span_range(t, dst, count)
            {
                return None;
            }
            Some(Op::VecMixS {
                dst,
                a: a_src,
                b: b_src,
                t,
                count,
            })
        }
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count,
                dst: tmp,
                a: src,
                s: lo,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: n,
                dst,
                a: ta,
                s: hi,
            },
        ) if count == n && ta == tmp => {
            if ranges_overlap(tmp, src, u16::from(count))
                || in_span_range(lo, tmp, count)
                || in_span_range(hi, tmp, count)
                || !temp_unused(tmp, count)
                || (dst > src && ranges_overlap(dst, src, u16::from(count)))
                || in_span_range(lo, dst, count)
                || in_span_range(hi, dst, count)
            {
                return None;
            }
            Some(Op::VecClampS {
                dst,
                src,
                lo,
                hi,
                count,
            })
        }
        _ => None,
    }
}

/// True when an adjacent pair has the shape `fuse_mix_pair_impl` can fuse, before overlap and
/// liveness checks.
#[inline]
fn is_mix_clamp_pair(first: Op, second: Op) -> bool {
    match (first, second) {
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count,
                dst: tmp,
                b: a_src,
                ..
            },
            Op::VecFmaddS {
                count: n, a: ta, c, ..
            },
        ) => count == n && ta == tmp && c == a_src,
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count,
                dst: tmp,
                ..
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: n,
                a: ta,
                ..
            },
        ) => count == n && ta == tmp,
        _ => false,
    }
}

/// Rewrites adjacent `VecBin::Sub`+`VecFmaddS` and `VecBinS::Max`+`VecBinS::Min` pairs. Returns
/// `None` when no pair fuses, so a shader without candidates keeps its op vector untouched.
#[inline(never)]
fn fuse_mix_clamp(ops: &[Op], num_regs: usize, scratch: &mut Scratch) -> Option<Vec<Op>> {
    if ops.len() < 2 || !ops.windows(2).any(|w| is_mix_clamp_pair(w[0], w[1])) {
        return None;
    }
    fill_jump_targets(ops, &mut scratch.targets);
    fill_read_counts(ops, num_regs, &mut scratch.reads);
    let mut remap = std::mem::take(&mut scratch.remap);
    remap.clear();
    let targets = &scratch.targets;
    let reads = &scratch.reads;
    // The rewrite copies lazily: the first fusion seeds `out` with the untouched prefix, so a
    // shader whose candidates never pair up pays no copy at all.
    let mut out: Vec<Op> = Vec::new();
    let mut copying = false;
    let mut i = 0;
    while i < ops.len() {
        if i + 1 < ops.len() && !targets[i + 1] && is_mix_clamp_pair(ops[i], ops[i + 1]) {
            if let Some(fused) =
                fuse_mix_pair_impl(ops[i], ops[i + 1], reads, Some((ops, targets, i + 1)))
            {
                if !copying {
                    copying = true;
                    out = Vec::with_capacity(ops.len());
                    out.extend_from_slice(&ops[..i]);
                    remap.extend(0..i as u32);
                }
                remap.push(out.len() as u32);
                remap.push(out.len() as u32);
                out.push(fused);
                i += 2;
                continue;
            }
        }
        if copying {
            remap.push(out.len() as u32);
            out.push(ops[i]);
        }
        i += 1;
    }
    if !copying {
        scratch.remap = remap;
        return None;
    }
    remap.push(out.len() as u32);
    remap_targets(&mut out, &remap);
    scratch.remap = remap;
    Some(out)
}

/// Constant bit pattern of `r` when no op in the stream writes it.
fn const_bits_of(const_inits: &[(u16, f32)], written: &[bool], r: u16) -> Option<u32> {
    if written.get(r as usize).copied().unwrap_or(true) {
        return None;
    }
    const_inits
        .iter()
        .find(|&&(cr, _)| cr == r)
        .map(|&(_, v)| v.to_bits())
}

/// Matches the `smoothstep` lowering after `reduce_uniform_divs` folded its division into a
/// reciprocal multiply, either as the seven scalar ops or the six-op form whose two `t` products
/// vectorized into one `VecBinS`, and returns the single fused op with bit-identical arithmetic.
fn match_smoothstep(
    ops: &[Op],
    targets: &[bool],
    written: &[bool],
    const_inits: &[(u16, f32)],
    i: usize,
) -> Option<(Op, usize)> {
    if i + 6 > ops.len() {
        return None;
    }
    let (d0, x, e0) = match ops[i] {
        Op::Sub { dst, a, b } => (dst, a, b),
        _ => return None,
    };
    let latest = |dsts: &[u16], r: u16| dsts.iter().rposition(|&d| d == r);
    let mut dsts = [0u16; 6];
    dsts[0] = d0;
    let (d1, inv) = match ops[i + 1] {
        Op::Mul { dst, a, b } => {
            let other = if a == d0 {
                b
            } else if b == d0 {
                a
            } else {
                return None;
            };
            (dst, other)
        }
        _ => return None,
    };
    if latest(&dsts[..1], inv).is_some() {
        return None;
    }
    dsts[1] = d1;
    let (d2, lo, hi) = match ops[i + 2] {
        Op::Clamp { dst, x: cx, lo, hi } if cx == d1 => (dst, lo, hi),
        _ => return None,
    };
    if latest(&dsts[..2], lo).is_some() || latest(&dsts[..2], hi).is_some() {
        return None;
    }
    dsts[2] = d2;
    let (out, len, three) = if matches!(
        ops[i + 3],
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 2,
            ..
        }
    ) {
        if i + 5 >= ops.len() {
            return None;
        }
        let (d3, d4, two) = match ops[i + 3] {
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 2,
                dst,
                a,
                s,
            } if a == d2 && s == d2 && latest(&dsts[..3], d2) == Some(2) => {
                let two = d2.checked_add(1)?;
                let d4 = dst.checked_add(1)?;
                if latest(&dsts[..3], two).is_some() || ranges_overlap(dst, d2, 2) {
                    return None;
                }
                (dst, d4, two)
            }
            _ => return None,
        };
        dsts[3] = d3;
        dsts[4] = d4;
        let (d5, three) = match ops[i + 4] {
            Op::Sub { dst, a, b } if b == d4 => (dst, a),
            _ => return None,
        };
        if latest(&dsts[..5], d4) != Some(4) || latest(&dsts[..5], three).is_some() {
            return None;
        }
        dsts[5] = d5;
        let out = match ops[i + 5] {
            Op::Mul { dst, a, b } => {
                let roles = (latest(&dsts[..6], a), latest(&dsts[..6], b));
                if roles == (Some(3), Some(5)) || roles == (Some(5), Some(3)) {
                    dst
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if const_bits_of(const_inits, written, two)? != 2.0f32.to_bits()
            || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
        {
            return None;
        }
        (out, 6usize, three)
    } else {
        if i + 6 >= ops.len() {
            return None;
        }
        let d3 = match ops[i + 3] {
            Op::Mul { dst, a, b } if a == d2 && b == d2 => dst,
            _ => return None,
        };
        dsts[3] = d3;
        let (d4, two) = match ops[i + 4] {
            Op::Mul { dst, a, b } => {
                let other = if a == d2 {
                    b
                } else if b == d2 {
                    a
                } else {
                    return None;
                };
                (dst, other)
            }
            _ => return None,
        };
        if latest(&dsts[..4], d2) != Some(2) || latest(&dsts[..4], two).is_some() {
            return None;
        }
        dsts[4] = d4;
        let (d5, three) = match ops[i + 5] {
            Op::Sub { dst, a, b } if b == d4 => (dst, a),
            _ => return None,
        };
        if latest(&dsts[..5], d4) != Some(4) || latest(&dsts[..5], three).is_some() {
            return None;
        }
        dsts[5] = d5;
        let out = match ops[i + 6] {
            Op::Mul { dst, a, b } => {
                let roles = (latest(&dsts[..6], a), latest(&dsts[..6], b));
                if roles == (Some(3), Some(5)) || roles == (Some(5), Some(3)) {
                    dst
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if const_bits_of(const_inits, written, two)? != 2.0f32.to_bits()
            || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
        {
            return None;
        }
        (out, 7usize, three)
    };
    if (i + 1..i + len).any(|k| targets.get(k).copied().unwrap_or(false)) {
        return None;
    }
    if const_bits_of(const_inits, written, lo)? != 0.0f32.to_bits()
        || const_bits_of(const_inits, written, hi)? != 1.0f32.to_bits()
        || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
    {
        return None;
    }
    for k in 0..6 {
        let r = dsts[k];
        if r == out || dsts[..k].contains(&r) {
            continue;
        }
        if !temp_dead_after(ops, targets, r, 1, i + len - 1) {
            return None;
        }
    }
    Some((
        Op::Smoothstep {
            dst: out,
            x,
            e0,
            e1: inv,
            count: 1,
            flags: 0b1111,
        },
        len,
    ))
}

/// True when `ops` holds a 6-op vector or 7-op scalar `smoothstep` lowering, both centered on a
/// `Sub`/`Mul`/`Clamp` prefix. One scan gates the whole pass before it builds any index.
#[inline]
fn has_smoothstep_candidate(ops: &[Op]) -> bool {
    let mut i = 2usize;
    while i < ops.len() {
        if matches!(ops[i], Op::Clamp { .. })
            && matches!(ops[i - 1], Op::Mul { .. })
            && matches!(ops[i - 2], Op::Sub { .. })
        {
            let vector = i + 3 < ops.len()
                && matches!(
                    ops[i + 1],
                    Op::VecBinS {
                        op: VecBinOp::Mul,
                        count: 2,
                        ..
                    }
                )
                && matches!(ops[i + 2], Op::Sub { .. })
                && matches!(ops[i + 3], Op::Mul { .. });
            let scalar = i + 4 < ops.len()
                && matches!(ops[i + 1], Op::Mul { .. })
                && matches!(ops[i + 2], Op::Mul { .. })
                && matches!(ops[i + 3], Op::Sub { .. })
                && matches!(ops[i + 4], Op::Mul { .. });
            if vector || scalar {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Fuses the scalar `smoothstep` lowering sequence into one `Smoothstep` op.
#[inline(never)]
fn fuse_smoothstep(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if !has_smoothstep_candidate(&shader.ops) {
        return;
    }
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    scratch.written.clear();
    scratch.written.resize(shader.num_regs, false);
    for op in &shader.ops {
        mark_writes(op, &mut scratch.written, true);
    }
    let mut ops = std::mem::take(&mut shader.ops);
    let mut keep: Vec<bool> = Vec::new();
    let mut changed = false;
    let mut i = 0;
    while i < ops.len() {
        let matched = match_smoothstep(
            &ops,
            &scratch.targets,
            &scratch.written,
            &shader.const_inits,
            i,
        );
        if let Some((fused, len)) = matched {
            if keep.is_empty() {
                keep = vec![true; ops.len()];
            }
            ops[i] = fused;
            for k in 1..len {
                keep[i + k] = false;
            }
            changed = true;
            i += len;
        } else {
            i += 1;
        }
    }
    shader.ops = if changed { retain_ops(ops, &keep) } else { ops };
}

/// The `VecBinS` opcode matching a `VecBin` whose operand is a broadcast scalar register.
fn broadcast_scalar_op(op: VecBinOp, broadcast_is_b: bool) -> Option<VecBinOp> {
    use VecBinOp::*;
    if broadcast_is_b {
        return Some(op);
    }
    match op {
        Add | Mul => Some(op),
        Sub => Some(SubR),
        Div => Some(DivR),
        Step => Some(StepR),
        StepR => Some(Step),
        SubR => Some(Sub),
        DivR => Some(Div),
        Min | Max => None,
    }
}

/// First `Mov` splat run that structurally folds into a following `VecBin`.
fn find_broadcast_vec_bin(ops: &[Op]) -> Option<usize> {
    let mut i = 0usize;
    while i < ops.len() {
        if broadcast_vec_bin_at(ops, i).is_some() {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Returns `(splat_lanes, scalar_src, vec_idx)` when `ops[i..]` is a `Mov` splat chain that
/// structurally folds into its `VecBin`.
fn broadcast_vec_bin_at(ops: &[Op], i: usize) -> Option<(usize, u16, usize)> {
    let src = match ops[i] {
        Op::Mov { dst, src } if dst == src.wrapping_add(1) => src,
        _ => return None,
    };
    let mut k = 1usize;
    while k < 3 && i + k < ops.len() {
        match ops[i + k] {
            Op::Mov { dst, src: s2 } if s2 == src && dst == src.wrapping_add(1 + k as u16) => {
                k += 1;
            }
            _ => break,
        }
    }
    let vec_idx = i + k;
    let Op::VecBin {
        op, count, a, b, ..
    } = *ops.get(vec_idx)?
    else {
        return None;
    };
    let n = u16::from(count);
    let target_is_b = b == src;
    let target_is_a = a == src;
    if n == k as u16 + 1
        && (2..=4).contains(&n)
        && (target_is_b || target_is_a)
        && src.checked_add(n).is_some()
        && broadcast_scalar_op(op, target_is_b).is_some()
    {
        Some((k, src, vec_idx))
    } else {
        None
    }
}

/// Folds `Mov` lane splats feeding a `VecBin` into one `VecBinS` with the splatted scalar.
#[inline(never)]
fn fold_broadcast_vec_bins(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let Some(first) = find_broadcast_vec_bin(&shader.ops) else {
        return;
    };
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    let mut ops = std::mem::take(&mut shader.ops);
    let mut keep: Vec<bool> = Vec::new();
    let mut changed = false;
    let mut i = first;
    while i < ops.len() {
        let Some((k, src, vec_idx)) = broadcast_vec_bin_at(&ops, i) else {
            i += 1;
            continue;
        };
        let Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } = ops[vec_idx]
        else {
            i += 1;
            continue;
        };
        let target_is_b = b == src;
        let other = if target_is_b { a } else { b };
        let removed_base = src.wrapping_add(1);
        let removed_count = k as u8;
        if !(i..=vec_idx).any(|idx| scratch.targets.get(idx).copied().unwrap_or(false))
            && !ranges_overlap(removed_base, other, u16::from(removed_count))
            && !in_span_range(src, dst, count)
        {
            if let Some(mapped) = broadcast_scalar_op(op, target_is_b) {
                if temp_dead_after(&ops, &scratch.targets, removed_base, removed_count, vec_idx) {
                    ops[vec_idx] = Op::VecBinS {
                        op: mapped,
                        count,
                        dst,
                        a: other,
                        s: src,
                    };
                    if keep.is_empty() {
                        keep = vec![true; ops.len()];
                    }
                    for j in 0..k {
                        keep[i + j] = false;
                    }
                    changed = true;
                    i = vec_idx + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    shader.ops = if changed { retain_ops(ops, &keep) } else { ops };
}

/// True when `ops` holds two adjacent `Mov`s, the only shape `pack_const_movs` can pack.
fn has_adjacent_movs(ops: &[Op]) -> bool {
    ops.windows(2)
        .any(|w| matches!((w[0], w[1]), (Op::Mov { .. }, Op::Mov { .. })))
}

/// True when `ops` holds the `VecMov`-3 plus `ArgDot3` pair `self_seed_arg_dot3` rewrites.
fn has_arg_dot3_seed(ops: &[Op]) -> bool {
    ops.windows(2)
        .any(|w| matches!(w[0], Op::VecMov { count: 3, .. }) && matches!(w[1], Op::ArgDot3 { .. }))
}

const CLEAN_CSE: u8 = 1;
const CLEAN_PROP: u8 = 2;
const CLEAN_DCE: u8 = 4;
const CLEAN_SINGLE: u8 = 8;

/// Op stream each cleanup pass last settled on, with a bit per pass known to be a no-op there, so
/// repeated cleanup triplets over unchanged ops are skipped.
#[derive(Default)]
struct CleanState {
    ops: Vec<Op>,
    mask: u8,
}

impl CleanState {
    /// True when every pass in `bits` is known to leave `ops` unchanged.
    #[inline(never)]
    fn skips(&self, bits: u8, ops: &[Op]) -> bool {
        (self.mask & bits) == bits && self.ops.as_slice() == ops
    }

    /// Records whether the passes in `bits` settled on `ops`, clearing stale bits on a new stream.
    #[inline(never)]
    fn record(&mut self, bits: u8, ops: &[Op], unchanged: bool) {
        if !unchanged {
            self.mask = 0;
            return;
        }
        if self.ops.as_slice() != ops {
            self.ops.clear();
            self.ops.extend_from_slice(ops);
            self.mask = 0;
        }
        self.mask |= bits;
    }

    /// Records that dead-op elimination left `ops` with no dead ops, preserving other bits only
    /// for an identical stream.
    #[inline(never)]
    fn record_dce_settled(&mut self, ops: &[Op]) {
        if self.ops.as_slice() != ops {
            self.ops.clear();
            self.ops.extend_from_slice(ops);
            self.mask = CLEAN_DCE;
        } else {
            self.mask |= CLEAN_DCE;
        }
    }
}

/// Runs copy propagation unless the stream is already known settled.
#[inline(never)]
fn cleanup_propagate(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) -> bool {
    if clean.skips(CLEAN_PROP, &shader.ops) {
        return false;
    }
    let changed = propagate_copies(&mut shader.ops, scratch);
    if !changed {
        clean.record(CLEAN_PROP, &shader.ops, true);
    }
    changed
}

/// Runs CSE, copy propagation and dead-op elimination once, recording which passes settled.
#[inline(never)]
fn cleanup_cse_prop_dce(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) {
    let n = shader.num_regs;
    let cse = eliminate_common_subexprs(&mut shader.ops, n, scratch);
    let prop = cleanup_propagate(shader, scratch, clean);
    let mut dce_changed = false;
    if !clean.skips(CLEAN_DCE, &shader.ops) {
        let before = shader.ops.len();
        shader.ops = eliminate_dead_ops(std::mem::take(&mut shader.ops), n, &mut scratch.refs);
        dce_changed = shader.ops.len() != before;
        clean.record_dce_settled(&shader.ops);
    }
    if !cse && !prop && !dce_changed {
        clean.record(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops, true);
    }
}

/// Runs copy propagation and dead-op elimination once, recording which passes settled.
#[inline(never)]
fn cleanup_prop_dce(shader: &mut CompiledShader, scratch: &mut Scratch, clean: &mut CleanState) {
    let prop = cleanup_propagate(shader, scratch, clean);
    let mut dce_changed = false;
    if !clean.skips(CLEAN_DCE, &shader.ops) {
        let before = shader.ops.len();
        shader.ops = eliminate_dead_ops(
            std::mem::take(&mut shader.ops),
            shader.num_regs,
            &mut scratch.refs,
        );
        dce_changed = shader.ops.len() != before;
        clean.record_dce_settled(&shader.ops);
    }
    if !prop && !dce_changed {
        clean.record(CLEAN_PROP | CLEAN_DCE, &shader.ops, true);
    }
}

/// Runs the copy propagation, single-definition copy and dead-op elimination fixpoint.
#[inline(never)]
fn cleanup_prop_single_defs(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) {
    let n = shader.num_regs;
    let mut settled = false;
    for _ in 0..4 {
        let mut changed = cleanup_propagate(shader, scratch, clean);
        changed |= propagate_single_defs(shader);
        if !clean.skips(CLEAN_DCE, &shader.ops) {
            let before = shader.ops.len();
            shader.ops = eliminate_dead_ops(std::mem::take(&mut shader.ops), n, &mut scratch.refs);
            changed |= shader.ops.len() != before;
            clean.record_dce_settled(&shader.ops);
        }
        if !changed {
            settled = true;
            break;
        }
    }
    clean.record(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops, settled);
}

/// Runs dead-op elimination unless the stream is already known settled, returning whether ops
/// were removed.
#[inline(never)]
fn cleanup_dce(shader: &mut CompiledShader, scratch: &mut Scratch, clean: &mut CleanState) -> bool {
    if clean.skips(CLEAN_DCE, &shader.ops) {
        return false;
    }
    let before = shader.ops.len();
    shader.ops = eliminate_dead_ops(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch.refs,
    );
    let changed = shader.ops.len() != before;
    clean.record_dce_settled(&shader.ops);
    changed
}

/// Optimizes `raw` in semantics-preserving passes and proves the result is safe for the VM.
#[inline(never)]
pub fn optimize_and_verify(raw: RawShader) -> Result<CompiledShader, String> {
    let RawShader {
        stage,
        ops,
        num_regs,
        const_inits,
        uniform_inits,
        one_reg: _,
        reflection,
    } = raw;
    let mut shader = CompiledShader {
        stage,
        setup_ops: Vec::new(),
        ops,
        num_regs: num_regs as usize,
        const_inits,
        uniform_inits,
        const_pool: Vec::new(),
        fast_ops: None,
        reflection,
        id: next_shader_id(),
    };
    let mut scratch = Scratch::default();
    let mut clean = CleanState::default();
    verify(&shader)?;

    // 0. Algebraic constant folding and fast-math identities over immutable draw constants.
    fold_constants(&mut shader, &mut scratch);
    fold_constant_branches(&mut shader, &mut scratch);
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    // The `Sqrt` a `pow(x, 0.5)` leaves behind only becomes `Rsqrt` when the peephole sees it.
    if reduce_const_pow(&mut shader) {
        fold_constants(&mut shader, &mut scratch);
    }
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    hoist_loop_invariants(&mut shader);

    // 1. Copy propagation and dead-op elimination.
    let n = shader.num_regs;
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }

    // 2. Basic-block CSE, then `Mul`+`Add` and `Sin`+`Cos` fusion.
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    fill_read_counts(&shader.ops, n, &mut scratch.reads);
    fill_write_counts(&shader.ops, n, &mut scratch.write_counts);
    shader.ops = fuse_mul_add(
        std::mem::take(&mut shader.ops),
        &scratch.reads,
        &scratch.write_counts,
    );
    shader.ops = fuse_windows(std::mem::take(&mut shader.ops), 2, WindowFuse::Pair(&[]));
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);

    // 3. Draw-level invariant hoisting, then `x / uniform` -> `x * (1 / uniform)`.
    let mut invariant = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if let Some(slot) = invariant.get_mut(r as usize) {
            *slot = true;
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if let Some(slot) = invariant.get_mut(r as usize) {
            *slot = true;
        }
    }
    fill_write_counts(&shader.ops, n, &mut scratch.write_counts);
    let (setup_ops, kept) = hoist_invariant_ops(
        std::mem::take(&mut shader.ops),
        &scratch.write_counts,
        &mut invariant,
    );
    shader.setup_ops = setup_ops;
    shader.ops = kept;
    reduce_uniform_divs(&mut shader);

    // 4. CSE again over the reduced ops, then sink single-use temporaries into their stores.
    let n = shader.num_regs;
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    shader.ops = sink_into_stores(std::mem::take(&mut shader.ops), n);

    // 5. Tiny-if conversion, the copy chains it exposes, then control-flow fusion.
    let mut inits = vec![false; shader.num_regs];
    let init_regs = shader.const_inits.iter().map(|&(r, _)| r);
    for r in init_regs.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut inits, r, true);
    }
    // A branch-free shader has no convertible `if`, so the pass and its index builds are skipped.
    if let Some(converted) = if_convert(
        &shader.ops,
        &mut shader.num_regs,
        &inits,
        false,
        &mut scratch.refs,
    ) {
        shader.ops = *converted;
    }
    let n = shader.num_regs;
    if !clean.skips(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops) {
        cleanup_prop_single_defs(&mut shader, &mut scratch, &mut clean);
    }
    let mut is_zero = invariant;
    is_zero.clear();
    is_zero.resize(n, false);
    for &(r, v) in &shader.const_inits {
        if let Some(slot) = is_zero.get_mut(r as usize) {
            *slot = v.to_bits() == 0;
        }
    }
    let exits = fuse_exits(std::mem::take(&mut shader.ops), &is_zero);
    fill_read_counts(&exits, n, &mut scratch.reads);
    let paired = fuse_windows(exits, 2, WindowFuse::Pair(&scratch.reads));
    let looped = fuse_windows(paired, 3, WindowFuse::LoopLtAnd(&scratch.reads));
    // `step(edge, x)` lowers to `Ge` plus `And` with `1.0`; fusing the pair first lets the
    // vector pass pack whole `step` calls instead of their two scalar halves.
    let stepped = if looped.iter().any(|op| matches!(op, Op::And { .. })) {
        let consts = immutable_consts(&shader);
        fuse_steps(looped, &consts)
    } else {
        looped
    };
    let clustered = cluster_for_vectorization_owned(stepped);
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    // A second pass sees the fused `IfCmp` and the vectorized `VecMaskedMov` bodies.
    inits.clear();
    inits.resize(shader.num_regs, false);
    let init_regs = shader.const_inits.iter().map(|&(r, _)| r);
    for r in init_regs.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut inits, r, true);
    }
    if let Some(converted) =
        if_convert_fixpoint(&shader.ops, &mut shader.num_regs, &inits, &mut scratch.refs)
    {
        shader.ops = converted;
    }
    // Inlined functions that end in `if (c) return a; return b;` gate their fall-through on a
    // running flag; both arms are pure ALU over dead temporaries, so they fold into `Select`s.
    // Only an `EndIfExit` gate can start one, and nothing else reads the constant table.
    if shader
        .ops
        .iter()
        .any(|op| matches!(op, Op::EndIfExit { .. }))
    {
        let consts = immutable_consts(&shader);
        if let Some(tails) = if_convert_exit_tails(&shader.ops, &mut shader.num_regs, &consts) {
            shader.ops = tails;
        }
    }
    // The inlined early-return gates become constant `MaskPush`es here; dropping them exposes
    // the straight-line arms to CSE and the vector pass below.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Canonical constant arms let the selects a loop conversion exposed coalesce into `VecSelect`.
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    pack_select_tuples(&mut shader);
    if shader.ops.iter().any(|op| matches!(op, Op::And { .. })) {
        let consts = immutable_consts(&shader);
        let ops = std::mem::take(&mut shader.ops);
        shader.ops = fuse_steps(ops, &consts);
    }
    let clustered = cluster_for_vectorization_owned(std::mem::take(&mut shader.ops));
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    if !clean.skips(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops) {
        cleanup_prop_single_defs(&mut shader, &mut scratch, &mut clean);
    }
    fold_constants(&mut shader, &mut scratch);
    // Copy propagation can turn a gate's condition into a direct constant read; fold it now and
    // let CSE merge the straight-line arms it exposes.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Integer and `sqrt` exponents lower to `Mul` chains and `Sqrt`/`Rsqrt`, not `Pow`.
    reduce_const_pow(&mut shader);

    // 6. Draw-level setup deduplication, dead constant pruning, allocation, then one final proof.
    optimize_setup_ops(&mut shader, &mut scratch);
    vectorize_setup_ops(&mut shader);
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    eliminate_dead_setup_ops(&mut shader, &mut scratch);
    fold_constants(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // The final fold turns the inlined early-return gates into constant `MaskPush`es; dropping
    // them here exposes the arms to CSE before allocation.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Fuse directional-search reductions and pack constant vector initializers before allocation.
    // Packing needs an adjacent `Mov` pair, the only shape it can rewrite.
    if has_adjacent_movs(&shader.ops) {
        reduction::pack_const_movs(&mut shader);
    }
    // A directional-search reduction starts at a `Dot3`; without one there is nothing to fuse.
    if shader.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })) {
        reduction::fuse(&mut shader.ops, shader.num_regs);
    }
    // `fuse` leaves dead copies (e.g. `Mov { dst: bestDot, src: p.y }`) between a seed `VecMov`
    // and its `ArgDot3`; dropping them lets `self_seed_arg_dot3` see the pair adjacent.
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    if has_arg_dot3_seed(&shader.ops) {
        reduction::self_seed_arg_dot3(&mut shader);
    }
    // A masked clear needs an `if` window; a branch-free shader has none to rewrite.
    if has_if_head(&shader.ops) {
        reduction::fuse_masked_clears(&mut shader);
    }
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    // `pack_const_movs` and the reduction passes create new constant tuples; canonicalize them
    // again so shorter tuples can share lanes and scalar reads follow the packed layout.
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    // Passes after the last vectorization expose new contiguous runs (and new dot chains), so
    // pack them here while the register file is still pre-allocation.
    let clustered = cluster_for_vectorization_owned(std::mem::take(&mut shader.ops));
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    // Dead writes into reused registers block copy-chain coalescing below; a straight-line
    // backward sweep removes them first.
    shader.ops = eliminate_dead_writes(std::mem::take(&mut shader.ops), shader.num_regs);
    // Copies that survived propagation because their sources were not contiguous become the
    // producers' destinations here, which also hands `fuse_dot3` contiguous operand ranges.
    for _ in 0..4 {
        if !coalesce_copy_chains(&mut shader) {
            break;
        }
    }
    // The last vectorization mints `VecMov`s after the copy chains ran, so propagate them once
    // more: reads of a copied range move to the copy's destination and the copy becomes dead.
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Only scalar `Sin`/`Cos` pairs survive to here; a contiguous run already packed into
    // `VecUn`. Fusing the remaining pairs adds no registers and cannot re-expand.
    shader.ops = fuse_sincos(std::mem::take(&mut shader.ops));
    fill_read_counts(&shader.ops, shader.num_regs, &mut scratch.reads);
    shader.ops = fuse_dot3(std::mem::take(&mut shader.ops), &scratch.reads);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    prune_dead_inits(&mut shader, &mut scratch);
    allocate_registers(&mut shader);
    // A shader just past the fast-path register cap trades its coldest pinned constants for
    // `LoadConst` splats; everything that already fits is left byte-for-byte alone.
    rematerialize_overflow_constants(&mut shader);
    // Allocation gives a register whose value nothing reads again to the very next write, so the
    // block-local overwrite proof only succeeds once the register file has been compacted.
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    // Copy propagation can leave a run's sources non-contiguous until allocation maps them
    // together, so one merge pass here catches pairs the earlier passes could not; it does not
    // reorder, so the allocator's register mapping stays valid.
    shader.ops = vectorize_runs_owned(std::mem::take(&mut shader.ops));
    // Final lowering: `mix`/`clamp` pairs become one op, then the static-uniformity pass batches
    // the uniform runs that survive. Both are the last writers, so their op indices stay valid.
    if let Some(fused) = fuse_mix_clamp(&shader.ops, shader.num_regs, &mut scratch) {
        shader.ops = fused;
    }
    fuse_smoothstep(&mut shader, &mut scratch);
    fold_broadcast_vec_bins(&mut shader, &mut scratch);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    shader.ops = eliminate_dead_writes(std::mem::take(&mut shader.ops), shader.num_regs);
    emit_uniform_spans(&mut shader, &mut scratch);
    verify(&shader)?;
    let loaded = loaded_builtin_mask(&shader.setup_ops) | loaded_builtin_mask(&shader.ops);
    shader.reflection.builtin_mask |= loaded;
    classify_trivial(&mut shader);
    // Stage transfers are packed last: `link` and `classify_trivial` read the scalar forms, and
    // allocation must see the registers before they are folded into one range.
    pack_stage_transfers(&mut shader);
    shader.reflection.needs_quad_neighbours = needs_quad_neighbours(&shader.ops);
    verify(&shader)?;
    Ok(shader)
}

/// Most uniform slots `branch_uniform_slots` reports.
const MAX_BRANCH_UNIFORMS: usize = 8;

/// Most definition hops `branch_uniform_slots` follows from a gate back to a uniform load.
const MAX_GATE_DEPTH: u8 = 4;

/// The registers whose value decides a gate's condition, `u16::MAX` where there is none.
fn gate_sources(op: &Op) -> [u16; 2] {
    const NONE: u16 = u16::MAX;
    match *op {
        Op::Lt { a, b, .. }
        | Op::Le { a, b, .. }
        | Op::Gt { a, b, .. }
        | Op::Ge { a, b, .. }
        | Op::Eq { a, b, .. }
        | Op::Ne { a, b, .. }
        | Op::And { a, b, .. }
        | Op::Or { a, b, .. }
        | Op::Mul { a, b, .. }
        | Op::Div { a, b, .. } => [a, b],
        Op::Step { edge, x, .. } => [edge, x],
        Op::Not { src, .. } | Op::Mov { src, .. } => [src, NONE],
        Op::Select { cond, .. } | Op::VecSelect { cond, .. } => [cond, NONE],
        _ => [NONE, NONE],
    }
}

/// Follows `reg` back to the uniform slots that produce it through at most `MAX_GATE_DEPTH`
/// definition hops of comparison, boolean, copy and gating-arithmetic ops.
fn collect_gate_slots(
    reg: u16,
    slot_of: &RegMap<u32>,
    def: &RegMap<Op>,
    depth: u8,
    tier: u8,
    out: &mut Vec<(u8, u32)>,
) {
    if let Some(slot) = slot_of.get(reg) {
        out.push((tier, slot));
        return;
    }
    if depth >= MAX_GATE_DEPTH {
        return;
    }
    let Some(op) = def.get(reg) else { return };
    for source in gate_sources(&op) {
        if source != u16::MAX {
            collect_gate_slots(source, slot_of, def, depth + 1, tier, out);
        }
    }
}

/// True when `slot` belongs to a scalar, non-sampler uniform. A `Mul` gate on a `vec3`/`vec4`
/// color would key the specialization cache per material and crowd out the `Pow` exponents.
fn scalar_uniform_slot(ir: &RawShader, slot: u32) -> bool {
    ir.reflection.uniforms.iter().any(|u| {
        !u.ty.is_sampler()
            && u.ty.scalar_count() == 1
            && u.block_name.is_none()
            && slot >= u32::from(u.offset)
            && slot < u32::from(u.offset) + u.array_len.max(1)
    })
}

/// Uniform scalar slots whose value can steer control flow, gate a subtree or become a `Pow`
/// exponent, most valuable first: gate and comparison operands, then `Pow` exponents (a
/// draw-constant exponent lowers `Pow` to a `Mul`/`Sqrt` chain), then `Mul`/`Div` gates on a
/// scalar uniform. Reports at most `MAX_BRANCH_UNIFORMS` slots, ascending within each tier.
#[inline(never)]
pub fn branch_uniform_slots(ir: &RawShader) -> Vec<u32> {
    let n = usize::from(ir.num_regs);
    let mut slot_of = RegMap::new(n);
    for &(reg, slot) in &ir.uniform_inits {
        if !slot_of.contains(reg) {
            slot_of.insert(reg, slot as u32);
        }
    }
    if slot_of.is_empty() {
        return Vec::new();
    }
    // Only a register with exactly one definition has a producer worth following.
    let mut writes = RegMap::new(n);
    let mut regs = Vec::new();
    for op in &ir.ops {
        regs.clear();
        op.collect_writes(&mut regs);
        for &r in &regs {
            let count = writes.get(r).unwrap_or(0);
            writes.insert(r, count + 1);
        }
    }
    let mut def = RegMap::new(n);
    for op in &ir.ops {
        regs.clear();
        op.collect_writes(&mut regs);
        for &r in &regs {
            if writes.get(r) == Some(1) {
                def.insert(r, *op);
            }
        }
    }

    let mut gates: Vec<u16> = Vec::new();
    let mut gated: Vec<u16> = Vec::new();
    let mut exponents: Vec<u16> = Vec::new();
    for op in &ir.ops {
        match *op {
            Op::MaskPush { cond, .. }
            | Op::LoopPush { cond, .. }
            | Op::ExitIf { cond, .. }
            | Op::Select { cond, .. }
            | Op::VecSelect { cond, .. } => gates.push(cond),
            Op::IfCmp { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::LoopLtAnd { a, b, .. }
            | Op::ExitIfCmp { a, b, .. } => {
                gates.push(a);
                gates.push(b);
            }
            Op::Mul { a, b, .. } => {
                gated.push(a);
                gated.push(b);
            }
            Op::Pow { b, .. } => exponents.push(b),
            _ => {}
        }
    }

    let mut found: Vec<(u8, u32)> = Vec::with_capacity(MAX_BRANCH_UNIFORMS);
    // Prioritize branch gates, then `Pow` exponents (replacing `Pow` with a `Mul`/`Sqrt` chain),
    // and only collect `Mul` gates when a branch is present so tint uniforms never crowd them out.
    let tiers: &[(u8, &Vec<u16>)] = if gates.is_empty() {
        &[(1u8, &exponents)]
    } else {
        &[(0u8, &gates), (1u8, &exponents), (2u8, &gated)]
    };
    for &(tier, regs) in tiers {
        for &reg in regs {
            collect_gate_slots(reg, &slot_of, &def, 0, tier, &mut found);
            if found.len() >= MAX_BRANCH_UNIFORMS {
                break;
            }
        }
        if found.len() >= MAX_BRANCH_UNIFORMS {
            break;
        }
    }
    // A per-material color is a poor specialization key: it fills the variant cache and loses the
    // `Pow` win for every later material, so tier-2 `Mul` gates only accept scalar uniforms.
    found.retain(|&(tier, slot)| tier != 2 || scalar_uniform_slot(ir, slot));

    let mut out: Vec<u32> = Vec::with_capacity(found.len());
    found.sort_unstable();
    for (_, slot) in found {
        if !out.contains(&slot) {
            out.push(slot);
        }
    }
    out.truncate(MAX_BRANCH_UNIFORMS);
    out
}

/// `ir` with every scalar uniform in `known` replaced by its value, optimized and verified. The
/// substituted register holds exactly the `f32` the VM would have loaded, so the result is
/// bit-exact for those values, and the constant branches, `Select`s and subtrees they gate fold
/// away. `compact_for_program` still owns lowering the wide stream for the VM.
#[inline(never)]
pub fn specialize_uniforms(ir: &RawShader, known: &[(u32, f32)]) -> Result<CompiledShader, String> {
    let mut specialized = ir.clone();
    let mut const_inits = std::mem::take(&mut specialized.const_inits);
    specialized.uniform_inits.retain(|&(reg, slot)| {
        match known.iter().find(|(known, _)| *known == slot as u32) {
            Some(&(_, value)) => {
                const_inits.push((reg, value));
                false
            }
            None => true,
        }
    });
    specialized.const_inits = const_inits;
    optimize_and_verify(specialized)
}

/// Rewrites `Div { a, b }` by a draw-invariant register into `Mul { a, inv }`, computing
/// `1 / b` once in `setup_ops`. A `setup_ops` output the body never overwrites is invariant too.
#[inline(never)]
fn reduce_uniform_divs(shader: &mut CompiledShader) {
    // Only a `Div` by a draw-invariant register is rewritten; without one nothing changes.
    if !shader.ops.iter().any(|op| matches!(op, Op::Div { .. })) {
        return;
    }
    let n = shader.num_regs;
    let mut written = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut written, true);
    }
    let mut eligible = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if !written.get(r as usize).copied().unwrap_or(true) {
            set_flag(&mut eligible, r, true);
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if !written.get(r as usize).copied().unwrap_or(true) {
            set_flag(&mut eligible, r, true);
        }
    }
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if !written.get(r as usize).copied().unwrap_or(true) {
                set_flag(&mut eligible, r, true);
            }
        }
    }
    let mut inv_cache = RegMap::new(n);
    let mut one_reg: Option<u16> = None;
    let mut next = n;
    for op in &mut shader.ops {
        let Op::Div { dst, a, b } = *op else { continue };
        if !eligible.get(b as usize).copied().unwrap_or(false) {
            continue;
        }
        let inv = match inv_cache.get(b) {
            Some(r) => r,
            None => {
                let one = match one_reg {
                    Some(r) => r,
                    None => {
                        let r = next as u16;
                        next += 1;
                        shader.const_inits.push((r, 1.0));
                        one_reg = Some(r);
                        r
                    }
                };
                let r = next as u16;
                next += 1;
                shader.setup_ops.push(Op::Div { dst: r, a: one, b });
                inv_cache.insert(b, r);
                r
            }
        };
        *op = Op::Mul { dst, a, b: inv };
    }
    shader.num_regs = next;
}

#[cfg(test)]
mod tests {
    use super::{loaded_builtin_mask, optimize_and_verify, verify};
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{
        builtin_id, BitOp, CmpOp, CompiledShader, GlApi, NullSampler, Op, RawShader,
        ShaderReflection, ShaderStage, TrivialFragment, VecBinOp, VecUnOp, MAX_MRT_OUTPUTS,
    };
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};

    fn frag(
        ops: Vec<Op>,
        num_regs: u16,
        consts: Vec<(u16, f32)>,
        uniforms: Vec<(u16, u16)>,
    ) -> RawShader {
        RawShader {
            stage: ShaderStage::Fragment,
            ops,
            num_regs,
            const_inits: consts,
            uniform_inits: uniforms,
            one_reg: 0,
            reflection: ShaderReflection::default(),
        }
    }

    fn lanes(f: impl Fn(usize) -> f32) -> Lane16 {
        Lane16::from_array(core::array::from_fn(f))
    }

    fn frag_builtins() -> FragmentBuiltins {
        FragmentBuiltins {
            frag_coord_x: lanes(|i| i as f32 + 0.5),
            frag_coord_y: lanes(|i| (i as f32) * 2.0 + 0.25),
            frag_coord_z: lanes(|_| 0.5),
            frag_coord_w: lanes(|i| 1.0 / (i as f32 + 2.0)),
            front_facing: Lane16::all_ones(),
            point_coord_x: lanes(|i| i as f32 * 0.125),
            point_coord_y: lanes(|i| i as f32 * 0.25),
        }
    }

    fn varyings() -> Vec<Lane16> {
        (0..4)
            .map(|s| lanes(|i| i as f32 * 0.5 + s as f32))
            .collect()
    }

    fn bits(lane: Lane16) -> [u32; 16] {
        let mut out = [0u32; 16];
        for q in 0..4usize {
            out[q * 4..q * 4 + 4].copy_from_slice(&lane.0[q].to_bits());
        }
        out
    }

    fn run_fragment(
        shader: &CompiledShader,
        uniforms: &[f32],
        inputs: &[Lane16],
        active: Lane16,
    ) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
        let mut vm = ShaderVm::new();
        vm.init_draw(shader, uniforms, &NullSampler);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            shader,
            uniforms,
            &NullSampler,
            &frag_builtins(),
            inputs,
            active,
            &mut outputs,
        );
        (outputs, alive)
    }

    /// Runs the raw and optimized shaders through the VM and compares every output lane.
    fn differential(
        raw: RawShader,
        uniforms: &[f32],
        inputs: &[Lane16],
        active: Lane16,
        tolerance: Option<f32>,
    ) -> CompiledShader {
        let mut plain = raw.clone().unoptimized();
        // `unoptimized()` skips the optimizer that fills `builtin_mask`, which the VM trusts.
        plain.reflection.builtin_mask = loaded_builtin_mask(&plain.ops);
        let optimized = optimize_and_verify(raw).expect("optimizer accepts the shader");
        let (out_plain, alive_plain) = run_fragment(&plain, uniforms, inputs, active);
        let (out_opt, alive_opt) = run_fragment(&optimized, uniforms, inputs, active);
        assert_eq!(bits(alive_plain), bits(alive_opt), "surviving lanes differ");
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                match tolerance {
                    None => assert_eq!(
                        bits(out_plain[slot][c]),
                        bits(out_opt[slot][c]),
                        "slot {slot} channel {c} differs"
                    ),
                    Some(tol) => {
                        let (a, b) = (out_plain[slot][c].to_array(), out_opt[slot][c].to_array());
                        for i in 0..16 {
                            assert!(
                                (a[i] - b[i]).abs() <= tol,
                                "slot {slot} channel {c} lane {i}: {} vs {}",
                                a[i],
                                b[i]
                            );
                        }
                    }
                }
            }
        }
        optimized
    }

    fn stores(base: u16) -> Vec<Op> {
        (0..4u16)
            .map(|c| Op::StoreOutput {
                slot: c,
                src: base + c,
            })
            .collect()
    }

    /// Loads `frag_coord_x` into r0 and varying slots 0..4 into r1..r4.
    fn prologue() -> Vec<Op> {
        let mut ops = vec![Op::LoadBuiltin {
            dst: 0,
            id: builtin_id::FRAG_COORD_X,
        }];
        ops.extend((0..4u16).map(|s| Op::LoadInput {
            dst: s + 1,
            slot: s,
        }));
        ops
    }

    fn with_prologue(mut body: Vec<Op>) -> Vec<Op> {
        let mut ops = prologue();
        ops.append(&mut body);
        ops
    }

    /// Runs `if_convert` with a register budget just past every register the input uses.
    fn convert(ops: &[Op]) -> Vec<Op> {
        let mut next = super::max_reg(ops);
        super::if_convert(ops, &mut next, &[], true, &mut super::RegRefs::default())
            .map(|converted| *converted)
            .unwrap_or_else(|| ops.to_vec())
    }

    #[test]
    fn branches_match_the_unoptimized_shader() {
        // if (fx < 8.0) { out0 = 1; out1 = 2; } else { out2 = 2; }
        let mut body = vec![
            Op::Mov { dst: 20, src: 7 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
            Op::Lt {
                dst: 10,
                a: 0,
                b: 8,
            },
            Op::MaskPush { cond: 10, skip: 13 },
            Op::MaskedMov { dst: 20, src: 5 },
            Op::MaskedMov { dst: 21, src: 6 },
            Op::MaskElse { skip: 15 },
            Op::MaskedMov { dst: 22, src: 6 },
            Op::MaskPop,
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 2.0), (7, 0.0), (8, 8.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.num_regs < 24,
            "allocation should shrink the register file, got {}",
            optimized.num_regs
        );
    }

    #[test]
    fn loops_with_break_match_the_unoptimized_shader() {
        // acc = 0; for (i = 0; i < 4; i++) { if (i == 2) break; acc += i; }
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 11, src: 7 },
            Op::LoopLt {
                a: 10,
                b: 6,
                exit: 15,
            },
            Op::Eq {
                dst: 12,
                a: 10,
                b: 8,
            },
            Op::MaskPush { cond: 12, skip: 11 },
            Op::Jump { target: 15 },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 10,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 7 },
            Op::Mov { dst: 20, src: 11 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 5 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 4.0), (7, 0.0), (8, 2.0)],
            Vec::new(),
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn fuses_mul_add_and_sin_cos() {
        let mut body = vec![
            Op::Mul {
                dst: 10,
                a: 1,
                b: 6,
            },
            Op::Add {
                dst: 11,
                a: 10,
                b: 7,
            },
            Op::Sin { dst: 12, src: 2 },
            Op::Cos { dst: 13, src: 2 },
            Op::Mov { dst: 14, src: 7 },
        ];
        body.extend(stores(11));
        let raw = frag(
            with_prologue(body),
            15,
            vec![(6, 3.0), (7, 0.5)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MulAdd { .. })),
            "expected a fused MulAdd: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::SinCos { .. })),
            "expected a fused SinCos: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn hoists_uniform_only_ops_into_setup() {
        // t = u0 * u1 + 0.5; out = t + varying.x
        let mut body = vec![
            Op::Mul { dst: 8, a: 5, b: 6 },
            Op::Add { dst: 9, a: 8, b: 7 },
            Op::Add {
                dst: 10,
                a: 9,
                b: 1,
            },
            Op::Mov { dst: 11, src: 7 },
            Op::Mov { dst: 12, src: 7 },
            Op::Mov { dst: 13, src: 7 },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            14,
            vec![(7, 0.5)],
            vec![(5, 0), (6, 1)],
        );
        let optimized = differential(raw, &[2.0, 3.0], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .setup_ops
                .iter()
                .any(|op| matches!(op, Op::MulAdd { .. } | Op::Mul { .. } | Op::Add { .. })),
            "uniform arithmetic should be hoisted: {:?}",
            optimized.setup_ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .all(|op| !matches!(op, Op::MulAdd { .. } | Op::Mul { .. })),
            "the uniform-only multiply should leave the per-fragment ops: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn rewrites_division_by_a_uniform_as_a_reciprocal_multiply() {
        let mut body = vec![
            Op::Div {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Mov { dst: 11, src: 7 },
            Op::Mov { dst: 12, src: 7 },
            Op::Mov { dst: 13, src: 7 },
        ];
        body.extend(stores(10));
        let raw = frag(with_prologue(body), 14, vec![(7, 0.0)], vec![(5, 0)]);
        let optimized = differential(raw, &[4.0], &varyings(), Lane16::all_ones(), Some(1e-6));
        assert!(
            optimized
                .setup_ops
                .iter()
                .any(|op| matches!(op, Op::Div { .. })),
            "the reciprocal should be computed in setup_ops: {:?}",
            optimized.setup_ops
        );
        assert!(
            optimized.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
            "the per-fragment division should be gone: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn coalesces_vector_runs() {
        let mut body = vec![
            Op::Add {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Add {
                dst: 11,
                a: 2,
                b: 6,
            },
            Op::Add {
                dst: 12,
                a: 3,
                b: 7,
            },
            Op::Add {
                dst: 13,
                a: 4,
                b: 8,
            },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            14,
            vec![(5, 1.0), (6, 2.0), (7, 3.0), (8, 4.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecBin { count: 4, .. })),
            "expected a vec4 add: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn drop_identity_moves_removes_vec_mov_aliases() {
        let ops = vec![
            Op::Mov { dst: 3, src: 3 },
            Op::VecMov {
                count: 3,
                dst: 4,
                src: 4,
            },
            Op::VecMov {
                count: 2,
                dst: 5,
                src: 6,
            },
            Op::Mov { dst: 7, src: 8 },
        ];
        let out = super::drop_identity_moves(ops);
        assert_eq!(
            out,
            vec![
                Op::VecMov {
                    count: 2,
                    dst: 5,
                    src: 6
                },
                Op::Mov { dst: 7, src: 8 }
            ]
        );
    }

    fn compiled_shader(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> CompiledShader {
        let reflection = ShaderReflection {
            builtin_mask: loaded_builtin_mask(&ops),
            ..Default::default()
        };
        CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops,
            num_regs,
            const_inits: consts,
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection,
        }
    }

    /// Runs `fuse_vec_fmsub` over a bare op list, returning the rewritten body.
    fn fmsub_ops(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> Vec<Op> {
        let mut shader = compiled_shader(ops, num_regs, consts);
        super::fuse_vec_fmsub(&mut shader);
        shader.ops
    }

    fn copy_group_ops(source_read_after: bool) -> Vec<Op> {
        let mut ops = vec![
            Op::LoadBuiltin {
                dst: 0,
                id: builtin_id::FRAG_COORD_X,
            },
            Op::LoadInput { dst: 1, slot: 0 },
            Op::LoadInput { dst: 2, slot: 1 },
            Op::LoadInput { dst: 3, slot: 2 },
            Op::VecMov {
                count: 3,
                dst: 10,
                src: 1,
            },
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
        ];
        let tail = if source_read_after { 1 } else { 0 };
        ops.push(Op::Mov { dst: 20, src: tail });
        ops.push(Op::StoreOutput { slot: 3, src: 20 });
        ops
    }

    #[test]
    fn coalesces_vec_mov_group_onto_its_dead_source() {
        let mut shader = compiled_shader(copy_group_ops(false), 24, Vec::new());
        let plain = shader.clone();
        super::allocate_registers(&mut shader);
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "the coalesced VecMov should become an identity: {:?}",
            shader.ops
        );
        assert!(
            shader.num_regs < plain.num_regs,
            "allocation should shrink the file"
        );
        let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
        let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
        assert_eq!(bits(alive_a), bits(alive_b));
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                assert_eq!(
                    bits(a[slot][c]),
                    bits(b[slot][c]),
                    "slot {slot} channel {c}"
                );
            }
        }
    }

    #[test]
    fn keeps_vec_mov_when_the_source_is_live_after_it() {
        let mut shader = compiled_shader(copy_group_ops(true), 24, Vec::new());
        let plain = shader.clone();
        super::allocate_registers(&mut shader);
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "a live source must block coalescing: {:?}",
            shader.ops
        );
        let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
        let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
        assert_eq!(bits(alive_a), bits(alive_b));
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                assert_eq!(
                    bits(a[slot][c]),
                    bits(b[slot][c]),
                    "slot {slot} channel {c}"
                );
            }
        }
    }

    fn fold_ops(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> Vec<Op> {
        let mut shader = compiled_shader(ops, 24, consts);
        super::fold_constants(&mut shader, &mut super::Scratch::default());
        shader.ops
    }

    #[test]
    fn folds_double_negation_abs_and_min_max_identities() {
        let out = fold_ops(
            vec![
                Op::Neg { dst: 10, src: 1 },
                Op::Neg { dst: 11, src: 10 },
                Op::Abs { dst: 12, src: 2 },
                Op::Abs { dst: 13, src: 12 },
                Op::Min {
                    dst: 14,
                    a: 3,
                    b: 3,
                },
                Op::Max {
                    dst: 15,
                    a: 4,
                    b: 4,
                },
            ],
            Vec::new(),
        );
        assert_eq!(out[1], Op::Mov { dst: 11, src: 1 });
        assert_eq!(out[3], Op::Mov { dst: 13, src: 12 });
        assert_eq!(out[4], Op::Mov { dst: 14, src: 3 });
        assert_eq!(out[5], Op::Mov { dst: 15, src: 4 });
    }

    #[test]
    fn does_not_fold_double_negation_after_the_inner_source_is_rewritten() {
        let out = fold_ops(
            vec![
                Op::Neg { dst: 10, src: 1 },
                Op::Mov { dst: 1, src: 2 },
                Op::Neg { dst: 11, src: 10 },
            ],
            Vec::new(),
        );
        assert!(matches!(out[2], Op::Neg { dst: 11, src: 10 }), "{out:?}");
    }

    #[test]
    fn folds_one_over_sqrt_into_rsqrt() {
        let out = fold_ops(
            vec![
                Op::Sqrt { dst: 10, src: 1 },
                Op::Div {
                    dst: 11,
                    a: 5,
                    b: 10,
                },
            ],
            vec![(5, 1.0)],
        );
        assert_eq!(out[1], Op::Rsqrt { dst: 11, src: 1 });
    }

    #[test]
    fn does_not_fold_one_over_sqrt_after_the_operand_is_rewritten() {
        let out = fold_ops(
            vec![
                Op::Sqrt { dst: 10, src: 1 },
                Op::Mov { dst: 1, src: 2 },
                Op::Div {
                    dst: 11,
                    a: 5,
                    b: 10,
                },
            ],
            vec![(5, 1.0)],
        );
        assert!(matches!(out[2], Op::Div { .. }), "{out:?}");
    }

    #[test]
    fn fuses_non_adjacent_sin_and_cos_in_one_block() {
        let out = super::fuse_sincos(vec![
            Op::Sin { dst: 10, src: 1 },
            Op::Add {
                dst: 20,
                a: 2,
                b: 3,
            },
            Op::Cos { dst: 11, src: 1 },
            Op::Mov { dst: 30, src: 10 },
        ]);
        assert_eq!(
            out[0],
            Op::SinCos {
                dst_sin: 10,
                dst_cos: 11,
                src: 1
            }
        );
        assert_eq!(out.len(), 3);
        assert!(!out.iter().any(|op| matches!(op, Op::Cos { .. })));
    }

    #[test]
    fn keeps_sin_and_cos_apart_when_the_source_changes_between() {
        let out = super::fuse_sincos(vec![
            Op::Sin { dst: 10, src: 1 },
            Op::Mov { dst: 1, src: 2 },
            Op::Cos { dst: 11, src: 1 },
        ]);
        assert!(
            !out.iter().any(|op| matches!(op, Op::SinCos { .. })),
            "{out:?}"
        );
        assert!(out.iter().any(|op| matches!(op, Op::Cos { .. })));
    }

    #[test]
    fn cse_reuses_cross3_and_norm3_results() {
        let mut ops = vec![
            Op::Cross3 {
                dst: 10,
                a: 1,
                b: 4,
            },
            Op::Cross3 {
                dst: 20,
                a: 1,
                b: 4,
            },
            Op::Norm3 { dst: 30, src: 1 },
            Op::Norm3 { dst: 40, src: 1 },
        ];
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        assert_eq!(
            ops[1],
            Op::VecMov {
                count: 3,
                dst: 20,
                src: 10
            }
        );
        assert_eq!(
            ops[3],
            Op::VecMov {
                count: 3,
                dst: 40,
                src: 30
            }
        );
    }

    #[test]
    fn cse_does_not_reuse_cross3_after_an_input_is_rewritten() {
        let mut ops = vec![
            Op::Cross3 {
                dst: 10,
                a: 1,
                b: 4,
            },
            Op::Mov { dst: 1, src: 2 },
            Op::Cross3 {
                dst: 20,
                a: 1,
                b: 4,
            },
        ];
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        assert!(matches!(ops[2], Op::Cross3 { .. }), "{ops:?}");
    }

    #[test]
    fn eliminates_dead_texture_samples_only_when_every_channel_is_dead() {
        let dead = vec![
            Op::Sample2D {
                dst: 2,
                sampler: 0,
                u: 0,
                v: 1,
            },
            Op::StoreOutput { slot: 0, src: 0 },
        ];
        let out = super::eliminate_dead_ops(dead, 8, &mut super::RegRefs::default());
        assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 0 }]);

        // Negative control: reading any one channel, including `.a` at `dst + 3`, keeps the
        // sample and its inputs.
        for src in 2..6u16 {
            let kept = vec![
                Op::Sample2D {
                    dst: 2,
                    sampler: 0,
                    u: 0,
                    v: 1,
                },
                Op::StoreOutput { slot: 0, src },
            ];
            let out = super::eliminate_dead_ops(kept.clone(), 8, &mut super::RegRefs::default());
            assert_eq!(out, kept, "channel {src} is live");
        }

        let dead_size = vec![
            Op::TextureSize2D {
                dst: 2,
                sampler: 0,
                lod: 0,
            },
            Op::StoreOutput { slot: 0, src: 0 },
        ];
        let out = super::eliminate_dead_ops(dead_size, 8, &mut super::RegRefs::default());
        assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 0 }]);

        let kept_size = vec![
            Op::TextureSize2D {
                dst: 2,
                sampler: 0,
                lod: 0,
            },
            Op::StoreOutput { slot: 0, src: 3 },
        ];
        let out = super::eliminate_dead_ops(kept_size.clone(), 8, &mut super::RegRefs::default());
        assert_eq!(out, kept_size, "the height channel is live");
    }

    #[test]
    fn cse_merges_identical_texture_size_queries() {
        let mut ops = vec![
            Op::TextureSize2D {
                dst: 10,
                sampler: 0,
                lod: 4,
            },
            Op::TextureSize2D {
                dst: 12,
                sampler: 0,
                lod: 4,
            },
            Op::TextureSize2D {
                dst: 14,
                sampler: 0,
                lod: 4,
            },
            Op::TextureSize2D {
                dst: 16,
                sampler: 0,
                lod: 4,
            },
        ];
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        assert_eq!(
            ops.iter()
                .filter(|op| matches!(op, Op::TextureSize2D { .. }))
                .count(),
            1,
            "{ops:?}"
        );
        for (i, dst) in [(1, 12), (2, 14), (3, 16)] {
            assert_eq!(
                ops[i],
                Op::VecMov {
                    count: 2,
                    dst,
                    src: 10
                },
                "{ops:?}"
            );
        }

        let mut vec3 = vec![
            Op::TextureSize3D {
                dst: 10,
                sampler: 2,
                lod: 4,
            },
            Op::TextureSize3D {
                dst: 13,
                sampler: 2,
                lod: 4,
            },
        ];
        let regs = super::max_reg(&vec3);
        super::eliminate_common_subexprs(&mut vec3, regs, &mut super::Scratch::default());
        assert_eq!(
            vec3[1],
            Op::VecMov {
                count: 3,
                dst: 13,
                src: 10
            }
        );
    }

    #[test]
    fn cse_keeps_texture_size_queries_apart_by_sampler_lod_and_block() {
        let mut ops = vec![
            Op::TextureSize2D {
                dst: 10,
                sampler: 0,
                lod: 4,
            },
            Op::TextureSize2D {
                dst: 12,
                sampler: 0,
                lod: 5,
            },
            Op::TextureSize2D {
                dst: 14,
                sampler: 1,
                lod: 4,
            },
            Op::TextureSize2D {
                dst: 16,
                sampler: 0,
                lod: 4,
            },
        ];
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        assert!(matches!(ops[1], Op::TextureSize2D { .. }), "{ops:?}");
        assert!(matches!(ops[2], Op::TextureSize2D { .. }), "{ops:?}");
        assert_eq!(
            ops[3],
            Op::VecMov {
                count: 2,
                dst: 16,
                src: 10
            }
        );

        // A write to the `lod` register invalidates the available query.
        let mut rewritten = vec![
            Op::TextureSize2D {
                dst: 10,
                sampler: 0,
                lod: 4,
            },
            Op::Mov { dst: 4, src: 5 },
            Op::TextureSize2D {
                dst: 12,
                sampler: 0,
                lod: 4,
            },
        ];
        let regs = super::max_reg(&rewritten);
        super::eliminate_common_subexprs(&mut rewritten, regs, &mut super::Scratch::default());
        assert!(
            matches!(rewritten[2], Op::TextureSize2D { .. }),
            "{rewritten:?}"
        );

        // A block boundary separates otherwise identical queries.
        let mut split = vec![
            Op::TextureSize2D {
                dst: 10,
                sampler: 0,
                lod: 4,
            },
            Op::Jump { target: 2 },
            Op::TextureSize2D {
                dst: 12,
                sampler: 0,
                lod: 4,
            },
        ];
        let regs = super::max_reg(&split);
        super::eliminate_common_subexprs(&mut split, regs, &mut super::Scratch::default());
        assert!(matches!(split[2], Op::TextureSize2D { .. }), "{split:?}");
    }

    #[test]
    fn complex_shader_stays_within_the_fast_register_cap() {
        let vs = r#"
            attribute vec3 a_pos;
            uniform mat4 u_mvp;
            varying vec3 v_world;
            varying vec3 v_normal;
            void main() {
                v_world = a_pos;
                v_normal = a_pos;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }
        "#;
        let fs = r#"
            precision mediump float;
            varying vec3 v_world;
            varying vec3 v_normal;
            uniform vec3 u_base;
            uniform float u_shininess;
            uniform vec3 u_light_pos[3];
            uniform vec3 u_light_color[3];
            void main() {
                vec3 n = normalize(v_normal);
                vec3 view_dir = normalize(vec3(0.0, 0.0, 4.5) - v_world);
                vec3 color = u_base * 0.12;
                for (int i = 0; i < 3; i++) {
                    vec3 l = normalize(u_light_pos[i] - v_world);
                    float diffuse = max(dot(n, l), 0.0);
                    vec3 half_vec = normalize(l + view_dir);
                    float spec = pow(max(dot(n, half_vec), 0.0), u_shininess);
                    color += u_light_color[i] * (u_base * diffuse + vec3(spec * 0.6));
                }
                gl_FragColor = vec4(color, 1.0);
            }
        "#;
        let program =
            crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl1, &[])
                .expect("the lit-torus shader compiles");
        assert!(
            program.fs.num_regs <= super::FAST_REG_LIMIT,
            "fragment stage uses {} registers, past the fast path",
            program.fs.num_regs
        );
        assert!(
            program.vs.num_regs <= super::FAST_REG_LIMIT,
            "vertex stage uses {} registers, past the fast path",
            program.vs.num_regs
        );
    }

    #[test]
    fn loop_invariant_vec_mov_coalesces_onto_its_source() {
        let ops = vec![
            Op::VecLoadInput {
                dst: 1,
                slot: 0,
                count: 3,
            },
            Op::Mov { dst: 0, src: 5 },
            Op::LoopLt {
                a: 0,
                b: 6,
                exit: 7,
            },
            Op::VecMov {
                count: 3,
                dst: 10,
                src: 1,
            },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                dst: 13,
                a: 10,
                b: 1,
            },
            Op::Add { dst: 0, a: 0, b: 7 },
            Op::LoopEnd { target: 2 },
            Op::StoreOutput { slot: 0, src: 13 },
            Op::StoreOutput { slot: 1, src: 14 },
            Op::StoreOutput { slot: 2, src: 15 },
        ];
        let mut shader = compiled_shader(ops, 20, vec![(5, 0.0), (6, 3.0), (7, 1.0)]);
        let plain = shader.clone();
        super::allocate_registers(&mut shader);
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "the loop-invariant copy should coalesce away: {:?}",
            shader.ops
        );
        let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
        let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
        assert_eq!(bits(alive_a), bits(alive_b));
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                assert_eq!(
                    bits(a[slot][c]),
                    bits(b[slot][c]),
                    "slot {slot} channel {c}"
                );
            }
        }
    }

    #[test]
    fn local_indexed_arrays_match_the_unoptimized_shader() {
        // array[clamp(idx)] = v; out = array[clamp(idx)]
        let mut body = vec![
            Op::StoreRegIndexed {
                base: 10,
                idx: 1,
                stride: 1,
                len: 2,
                src: 2,
            },
            Op::LoadRegIndexed {
                dst: 20,
                base: 10,
                idx: 1,
                stride: 1,
                len: 2,
            },
            Op::Mov { dst: 21, src: 12 },
            Op::Mov { dst: 22, src: 12 },
            Op::Mov { dst: 23, src: 12 },
        ];
        body.extend(stores(20));
        let raw = frag(with_prologue(body), 24, vec![(12, 0.0)], Vec::new());
        let inputs = vec![lanes(|i| (i % 2) as f32), lanes(|i| i as f32 * 0.25)];
        differential(raw, &[], &inputs, Lane16::all_ones(), None);
    }

    #[test]
    fn discard_retires_only_the_masked_lanes() {
        // if (fx < 8.5) discard; out = color;
        let mut body = vec![
            Op::Lt {
                dst: 10,
                a: 0,
                b: 8,
            },
            Op::MaskPush { cond: 10, skip: 8 },
            Op::Discard,
            Op::MaskPop,
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(8, 8.5), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
            Vec::new(),
        );
        let partial = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::mask_from_bools([false, false, true, true]),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        differential(raw, &[], &varyings(), partial, None);
    }

    #[test]
    fn rejects_out_of_bounds_registers() {
        let shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::Mov { dst: 5, src: 0 }],
            num_regs: 2,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(verify(&shader).is_err(), "register 5 is past num_regs");
    }

    #[test]
    fn rejects_out_of_bounds_register_ranges() {
        let sample = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::Sample2D {
                dst: 2,
                sampler: 0,
                u: 0,
                v: 1,
            }],
            num_regs: 4,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(verify(&sample).is_err(), "Sample2D writes dst..dst+4");

        let ret = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::ReturnVec4 { src: 3 }],
            num_regs: 6,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(verify(&ret).is_err(), "ReturnVec4 reads src..src+4");

        let indexed = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::LoadRegIndexed {
                dst: 0,
                base: 4,
                idx: 0,
                stride: 2,
                len: 2,
            }],
            num_regs: 6,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(
            verify(&indexed).is_err(),
            "an indexed range must stay in bounds"
        );
    }

    #[test]
    fn rejects_out_of_bounds_jump_targets() {
        let shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::Jump { target: 100 }],
            num_regs: 1,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(
            verify(&shader).is_err(),
            "jump target 100 is past the program"
        );
    }

    #[test]
    fn rejects_backward_targets_on_forward_only_ops() {
        // Only `Jump` and `LoopEnd` may point backward. An optimizer bug that turned a forward
        // skip into a back edge would otherwise loop uncounted in the VM.
        let if_cmp = compiled(
            vec![
                Op::IfCmp {
                    op: CmpOp::Lt,
                    a: 0,
                    b: 0,
                    skip: 0,
                },
                Op::MaskPop,
            ],
            1,
            Vec::new(),
        );
        assert!(
            verify(&if_cmp).is_err(),
            "a backward IfCmp skip must be rejected"
        );

        let loop_push = compiled(
            vec![Op::LoopPush { cond: 0, exit: 0 }, Op::LoopEnd { target: 0 }],
            1,
            Vec::new(),
        );
        assert!(
            verify(&loop_push).is_err(),
            "a backward LoopPush exit must be rejected"
        );

        // Negative control: the same shapes are legal when the skip is strictly forward, and a
        // `LoopEnd` back edge stays legal.
        let forward = compiled(
            vec![
                Op::LoopLt {
                    a: 0,
                    b: 1,
                    exit: 3,
                },
                Op::Add { dst: 0, a: 0, b: 1 },
                Op::LoopEnd { target: 0 },
                Op::Mov { dst: 0, src: 0 },
            ],
            2,
            Vec::new(),
        );
        verify(&forward).expect("a forward exit and a backward LoopEnd are legal");
    }

    #[test]
    fn shader_ids_are_unique_nonzero_and_monotonic() {
        let first = super::next_shader_id();
        let second = super::next_shader_id();
        assert!(first != 0 && second != 0, "ids never start at zero");
        assert!(second > first, "{first} then {second}");
        let a =
            optimize_and_verify(frag(stores(0), 4, vec![(0, 1.0)], Vec::new())).expect("compiles");
        let b =
            optimize_and_verify(frag(stores(0), 4, vec![(0, 1.0)], Vec::new())).expect("compiles");
        assert!(
            a.id != 0 && b.id != 0 && a.id != b.id,
            "{} vs {}",
            a.id,
            b.id
        );
    }

    #[test]
    fn integer_bitwise_shader_matches_glsl_semantics() {
        // The frontend lowers `&`/`|`/`^` to `BitBin` and `~x` to `x ^ -1`, so the VM must see
        // integer lanes: `6&3`, `6|3`, `6^3`, `~5` reach the output as 2, 7, 5 and -6.
        let vs = concat!(
            "#version 300 es\n",
            "precision highp float;\n",
            "in vec2 p;\n",
            "void main(){gl_Position=vec4(p,0.0,1.0);}"
        );
        let fs = concat!(
            "#version 300 es\n",
            "precision highp float;\n",
            "precision highp int;\n",
            "out vec4 o;\n",
            "void main(){int a=6;int b=3;int u=5;\n",
            "o=vec4(float(a&b),float(a|b),float(a^b),float(~u));}"
        );
        let program =
            crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl2, &[])
                .expect("the bitwise shader compiles");
        let (out, _) = run_fragment(&program.fs, &[], &[], Lane16::all_ones());
        for (c, want) in [2.0f32, 7.0, 5.0, -6.0].into_iter().enumerate() {
            assert_eq!(out[0][c].to_array(), [want; 16], "channel {c}");
        }
    }

    #[test]
    fn rejects_mask_stack_overflow_and_underflow() {
        let mut ops = vec![Op::MaskPush { cond: 0, skip: 64 }; 64];
        ops.push(Op::MaskPop);
        let overflow = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops,
            num_regs: 1,
            const_inits: vec![(0, 1.0)],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(
            verify(&overflow).is_err(),
            "64 nested pushes must be rejected"
        );

        let underflow = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![Op::MaskPop],
            num_regs: 1,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        assert!(
            verify(&underflow).is_err(),
            "a bare mask pop must be rejected"
        );
    }

    /// The rasterizer batches line fragments on this flag, so it must describe the original body
    /// and survive `compact_for_program` lowering `ops` away.
    #[test]
    fn reflection_flags_quad_neighbour_reads_across_compaction() {
        let mut dx_ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::DfDx { dst: 1, src: 0 },
        ];
        dx_ops.extend(stores(1));
        let dx = optimize_and_verify(frag(dx_ops, 8, Vec::new(), Vec::new())).expect("compiles");
        assert!(
            dx.reflection.needs_quad_neighbours,
            "dFdx reads neighbouring lanes"
        );
        assert!(
            dx.ops.iter().any(|op| matches!(op, Op::DfDx { .. })),
            "dFdx survives the passes"
        );
        let mut dx_compact = dx.clone();
        dx_compact.compact_for_program();
        assert!(
            dx_compact.reflection.needs_quad_neighbours,
            "compaction keeps the dFdx flag"
        );

        let mut sample_ops = vec![
            Op::LoadInput { dst: 0, slot: 2 },
            Op::LoadInput { dst: 1, slot: 3 },
            Op::Sample2D {
                dst: 2,
                sampler: 0,
                u: 0,
                v: 1,
            },
        ];
        sample_ops.extend(stores(2));
        let sampled =
            optimize_and_verify(frag(sample_ops, 8, Vec::new(), Vec::new())).expect("compiles");
        assert!(
            sampled.reflection.needs_quad_neighbours,
            "texture2D derives its LOD from lanes"
        );
        let mut sampled_compact = sampled.clone();
        sampled_compact.compact_for_program();
        assert!(
            sampled_compact.fast_ops.is_some(),
            "the sampler program lowers"
        );
        assert!(
            sampled_compact.ops.is_empty(),
            "lowering drops the wide stream"
        );
        assert!(
            sampled_compact.reflection.needs_quad_neighbours,
            "lowering keeps the texture2D flag"
        );

        // Explicit-LOD sampling and `texelFetch` read no neighbouring lanes.
        let mut lod_ops = vec![
            Op::LoadInput { dst: 0, slot: 2 },
            Op::LoadInput { dst: 1, slot: 3 },
            Op::Sample2DLod {
                dst: 2,
                sampler: 0,
                u: 0,
                v: 1,
                lod: 4,
            },
            Op::TexelFetch2D {
                dst: 6,
                sampler: 1,
                x: 0,
                y: 1,
                lod: 4,
            },
        ];
        lod_ops.extend(stores(6));
        let explicit =
            optimize_and_verify(frag(lod_ops, 12, Vec::new(), vec![(4, 0)])).expect("compiles");
        assert!(
            explicit
                .ops
                .iter()
                .any(|op| matches!(op, Op::Sample2DLod { .. } | Op::TexelFetch2D { .. })),
            "both explicit lookups survive the passes"
        );
        assert!(
            !explicit.reflection.needs_quad_neighbours,
            "explicit lookups read no lanes"
        );

        let color = vec![(0, 1.0), (1, 2.0), (2, 3.0), (3, 4.0)];
        let plain = optimize_and_verify(frag(stores(0), 4, color, Vec::new())).expect("compiles");
        assert!(
            !plain.reflection.needs_quad_neighbours,
            "pure ALU reads no neighbouring lanes"
        );
    }

    #[test]
    fn classifies_trivial_fragment_shaders() {
        let consts = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
        let constant =
            optimize_and_verify(frag(stores(0), 4, consts, Vec::new())).expect("compiles");
        assert_eq!(
            constant.reflection.trivial,
            Some(TrivialFragment::ConstantColor([
                0.25f32.to_bits(),
                0.5f32.to_bits(),
                0.75f32.to_bits(),
                1.0f32.to_bits()
            ]))
        );

        let uniforms = vec![(0, 4), (1, 5), (2, 6), (3, 7)];
        let uniform =
            optimize_and_verify(frag(stores(0), 4, Vec::new(), uniforms)).expect("compiles");
        assert_eq!(
            uniform.reflection.trivial,
            Some(TrivialFragment::UniformColor { uniform_offset: 4 })
        );

        let mut varying_ops = (0..4u16)
            .map(|s| Op::LoadInput {
                dst: s,
                slot: s + 8,
            })
            .collect::<Vec<_>>();
        varying_ops.extend(stores(0));
        let varying =
            optimize_and_verify(frag(varying_ops, 4, Vec::new(), Vec::new())).expect("compiles");
        assert_eq!(
            varying.reflection.trivial,
            Some(TrivialFragment::VaryingColor { varying_slot: 8 })
        );

        let mut sampled_ops = vec![
            Op::LoadInput { dst: 0, slot: 2 },
            Op::LoadInput { dst: 1, slot: 3 },
            Op::Sample2D {
                dst: 2,
                sampler: 3,
                u: 0,
                v: 1,
            },
        ];
        sampled_ops.extend(stores(2));
        let sampled =
            optimize_and_verify(frag(sampled_ops, 6, Vec::new(), Vec::new())).expect("compiles");
        assert_eq!(
            sampled.reflection.trivial,
            Some(TrivialFragment::Sampled2D {
                sampler_slot: 3,
                uv_varying_slot: 2
            })
        );

        let reflection = ShaderReflection {
            uses_discard: true,
            ..Default::default()
        };
        let discarding = RawShader {
            stage: ShaderStage::Fragment,
            ops: stores(0),
            num_regs: 4,
            const_inits: vec![(0, 1.0), (1, 0.0), (2, 0.0), (3, 1.0)],
            uniform_inits: Vec::new(),
            one_reg: 0,
            reflection,
        };
        let discarding = optimize_and_verify(discarding).expect("compiles");
        assert_eq!(discarding.reflection.trivial, None);
    }

    #[test]
    fn classifies_shaders_that_end_in_return_vec4() {
        let ret = vec![Op::ReturnVec4 { src: 0 }];
        let consts = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
        let constant =
            optimize_and_verify(frag(ret.clone(), 4, consts, Vec::new())).expect("compiles");
        assert_eq!(
            constant.reflection.trivial,
            Some(TrivialFragment::ConstantColor([
                0.25f32.to_bits(),
                0.5f32.to_bits(),
                0.75f32.to_bits(),
                1.0f32.to_bits()
            ]))
        );

        let uniforms = vec![(0, 4), (1, 5), (2, 6), (3, 7)];
        let uniform =
            optimize_and_verify(frag(ret.clone(), 4, Vec::new(), uniforms)).expect("compiles");
        assert_eq!(
            uniform.reflection.trivial,
            Some(TrivialFragment::UniformColor { uniform_offset: 4 })
        );

        let mut varying_ops = (0..4u16)
            .map(|s| Op::LoadInput {
                dst: s,
                slot: s + 8,
            })
            .collect::<Vec<_>>();
        varying_ops.extend(ret);
        let varying =
            optimize_and_verify(frag(varying_ops, 4, Vec::new(), Vec::new())).expect("compiles");
        assert_eq!(
            varying.reflection.trivial,
            Some(TrivialFragment::VaryingColor { varying_slot: 8 })
        );

        let sampled_ops = vec![
            Op::LoadInput { dst: 0, slot: 2 },
            Op::LoadInput { dst: 1, slot: 3 },
            Op::Sample2D {
                dst: 2,
                sampler: 3,
                u: 0,
                v: 1,
            },
            Op::ReturnVec4 { src: 2 },
        ];
        let sampled =
            optimize_and_verify(frag(sampled_ops, 6, Vec::new(), Vec::new())).expect("compiles");
        assert_eq!(
            sampled.reflection.trivial,
            Some(TrivialFragment::Sampled2D {
                sampler_slot: 3,
                uv_varying_slot: 2
            })
        );
    }

    #[test]
    fn control_flow_keeps_a_return_vec4_shader_off_the_fast_path() {
        // `if (c) discard;` then `gl_FragColor = vec4(0.25, 0.5, 0.75, 1.0)`.
        let color = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
        let mut discarding = vec![
            Op::Lt { dst: 4, a: 0, b: 5 },
            Op::MaskPush { cond: 4, skip: 4 },
            Op::Discard,
            Op::MaskPop,
        ];
        discarding.push(Op::ReturnVec4 { src: 0 });
        let mut consts = color.clone();
        consts.push((5, 2.0));
        let discarding =
            optimize_and_verify(frag(discarding, 6, consts, Vec::new())).expect("compiles");
        assert_eq!(discarding.reflection.trivial, None);

        // `if (c) out.g = out.b;` then the same store.
        let mut branched = vec![
            Op::Lt { dst: 4, a: 0, b: 5 },
            Op::MaskPush { cond: 4, skip: 4 },
            Op::MaskedMov { dst: 1, src: 2 },
            Op::MaskPop,
        ];
        branched.push(Op::ReturnVec4 { src: 0 });
        let mut consts = color;
        consts.push((5, 2.0));
        let branched =
            optimize_and_verify(frag(branched, 6, consts, Vec::new())).expect("compiles");
        assert_eq!(branched.reflection.trivial, None);
    }

    #[test]
    fn reflection_records_the_loaded_builtins() {
        let color = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
        let plain = optimize_and_verify(frag(stores(0), 4, color, Vec::new())).expect("compiles");
        assert_eq!(plain.reflection.builtin_mask, 0);

        let mut ops = vec![Op::LoadBuiltin {
            dst: 0,
            id: builtin_id::FRAG_COORD_X,
        }];
        ops.extend(stores(0));
        let loaded = optimize_and_verify(frag(ops, 4, Vec::new(), Vec::new())).expect("compiles");
        assert_ne!(
            loaded.reflection.builtin_mask & (1u16 << builtin_id::FRAG_COORD_X),
            0
        );
        assert_eq!(loaded.reflection.builtin_mask.count_ones(), 1);
    }

    #[test]
    fn fuses_flag_clearing_ifs_into_exit_ops() {
        let zero = [true];
        let with_gate = vec![
            Op::MaskPush { cond: 0, skip: 2 },
            Op::MaskedMov { dst: 3, src: 0 },
            Op::MaskPop,
            Op::MaskPush { cond: 3, skip: 9 },
        ];
        let fused = super::fuse_exits(with_gate, &zero);
        assert!(
            matches!(
                fused.as_slice(),
                [Op::ExitIf {
                    cond: 0,
                    flag: 3,
                    skip: 9
                }]
            ),
            "{fused:?}"
        );

        let without_gate = vec![
            Op::MaskedMov { dst: 3, src: 0 },
            Op::MaskPop,
            Op::MaskPush { cond: 3, skip: 9 },
        ];
        let fused = super::fuse_exits(without_gate, &zero);
        assert!(
            matches!(fused.as_slice(), [Op::EndIfExit { flag: 3, skip: 9 }]),
            "{fused:?}"
        );
    }

    #[test]
    fn cse_reuses_a_duplicate_expression_in_a_block() {
        let mut ops = vec![
            Op::Add { dst: 2, a: 0, b: 1 },
            Op::Mul { dst: 3, a: 2, b: 1 },
            Op::Add { dst: 4, a: 0, b: 1 },
            Op::Add { dst: 7, a: 1, b: 0 },
            Op::Sub { dst: 5, a: 0, b: 1 },
            Op::Sub { dst: 6, a: 1, b: 0 },
        ];
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        assert!(matches!(ops[2], Op::Mov { dst: 4, src: 2 }), "{:?}", ops[2]);
        assert!(matches!(ops[3], Op::Mov { dst: 7, src: 2 }), "{:?}", ops[3]);
        assert!(
            matches!(ops[5], Op::Sub { dst: 6, a: 1, b: 0 }),
            "{:?}",
            ops[5]
        );
    }

    #[test]
    fn vectorizer_refuses_overlapping_self_moves() {
        let aliasing = vec![Op::Mov { dst: 1, src: 0 }, Op::Mov { dst: 2, src: 1 }];
        assert_eq!(super::vectorize_runs(&aliasing).len(), 2);
    }

    #[test]
    fn fuses_comparisons_into_control_flow() {
        let fused = super::fuse_pair(
            Op::Ge { dst: 2, a: 0, b: 1 },
            Op::ExitIf {
                cond: 2,
                flag: 3,
                skip: 9,
            },
            &[1; 8],
        );
        assert!(
            matches!(
                fused,
                Some(Op::ExitIfCmp {
                    op: CmpOp::Ge,
                    a: 0,
                    b: 1,
                    flag: 3,
                    skip: 9
                })
            ),
            "{fused:?}"
        );
    }

    #[test]
    fn folds_constant_arithmetic_into_a_constant_move() {
        // t = 2 + 3; out = t + varying.x
        let mut body = vec![
            Op::Add { dst: 8, a: 5, b: 6 },
            Op::Add {
                dst: 10,
                a: 8,
                b: 1,
            },
            Op::Mov { dst: 11, src: 7 },
            Op::Mov { dst: 12, src: 7 },
            Op::Mov { dst: 13, src: 7 },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            14,
            vec![(5, 2.0), (6, 3.0), (7, 0.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.const_inits.iter().any(|&(_, v)| v == 5.0),
            "2 + 3 should become a 5.0 draw constant: {:?}",
            optimized.const_inits
        );
    }

    #[test]
    fn applies_fast_math_identities() {
        // out = (x + 0) * 1; y = (x * 0); z = x / 1; w = x - 0
        let mut body = vec![
            Op::Add {
                dst: 10,
                a: 1,
                b: 7,
            },
            Op::Mul {
                dst: 11,
                a: 2,
                b: 8,
            },
            Op::Mul {
                dst: 12,
                a: 3,
                b: 7,
            },
            Op::Div {
                dst: 13,
                a: 4,
                b: 8,
            },
            Op::Sub {
                dst: 14,
                a: 1,
                b: 7,
            },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            20,
            vec![(7, 0.0), (8, 1.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.ops.iter().all(|op| !matches!(
                op,
                Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } | Op::Div { .. }
            )),
            "every identity op should fold to a move: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn never_folds_a_register_written_more_than_once() {
        // Loop induction: `i = 0; while (i < 3) { i = i + 1; }` must not fold `i`.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::LoopLt {
                a: 10,
                b: 6,
                exit: 13,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 8 },
            Op::Mov { dst: 20, src: 10 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 3.0), (7, 0.0)],
            Vec::new(),
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn if_convert_rewrites_a_tiny_branch_into_selects() {
        let ops = vec![
            Op::Lt { dst: 1, a: 0, b: 2 },
            Op::MaskPush { cond: 1, skip: 3 },
            Op::MaskedMov { dst: 3, src: 4 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 3 },
        ];
        let converted = convert(&ops);
        assert!(
            matches!(
                converted.as_slice(),
                [
                    Op::Lt { .. },
                    Op::Select {
                        dst: 3,
                        cond: 1,
                        t: 4,
                        f: 3
                    },
                    Op::StoreOutput { .. }
                ]
            ),
            "{converted:?}"
        );
    }

    #[test]
    fn if_convert_refuses_an_if_nested_in_another_mask() {
        // if (a) { if (b) { dst = src; } } must keep the inner mask, or the outer lanes leak.
        let ops = vec![
            Op::Lt { dst: 1, a: 0, b: 2 },
            Op::MaskPush { cond: 1, skip: 6 },
            Op::Lt { dst: 3, a: 0, b: 2 },
            Op::MaskPush { cond: 3, skip: 5 },
            Op::MaskedMov { dst: 5, src: 4 },
            Op::MaskPop,
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 5 },
        ];
        let converted = convert(&ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 3, .. })),
            "the nested if must stay a mask: {converted:?}"
        );
    }

    #[test]
    fn if_convert_converts_a_loop_local_if() {
        // for (i...) { t = x; if (c) { t = y; } acc += t; } with `t` read only inside the loop.
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 9 },
            Op::Mov { dst: 4, src: 0 },
            Op::Lt { dst: 5, a: 0, b: 6 },
            Op::MaskPush { cond: 5, skip: 5 },
            Op::MaskedMov { dst: 4, src: 7 },
            Op::MaskPop,
            Op::MaskedAdd { dst: 3, a: 3, b: 4 },
            Op::MaskedAdd { dst: 2, a: 2, b: 8 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 3 },
        ];
        let converted = convert(&ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::Select { cond: 5, .. })),
            "the loop-local if should become a Select: {converted:?}"
        );
        assert!(
            !converted
                .iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
            "the MaskPush should be gone: {converted:?}"
        );
    }

    #[test]
    fn if_convert_refuses_a_loop_local_if_read_after_the_loop() {
        // Same loop, but `t` is read after `LoopEnd`, so exited lanes would observe the clobber.
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 9 },
            Op::Mov { dst: 4, src: 0 },
            Op::Lt { dst: 5, a: 0, b: 6 },
            Op::MaskPush { cond: 5, skip: 5 },
            Op::MaskedMov { dst: 4, src: 7 },
            Op::MaskPop,
            Op::MaskedAdd { dst: 3, a: 3, b: 4 },
            Op::MaskedAdd { dst: 2, a: 2, b: 8 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 4 },
        ];
        let converted = convert(&ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
            "the if must stay a mask when its dst escapes the loop: {converted:?}"
        );
    }

    #[test]
    fn if_convert_inside_a_loop_matches_the_unoptimized_shader() {
        // for (i = 0; i < fx; i++) { t = fx; if (t < 8) { t = 2; } acc += t; }
        // `fx` diverges per lane, so lanes leave the loop after different iteration counts.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 11, src: 7 },
            Op::Mov { dst: 14, src: 0 },
            Op::LoopLt {
                a: 10,
                b: 14,
                exit: 17,
            },
            Op::Mov { dst: 12, src: 0 },
            Op::Lt {
                dst: 13,
                a: 12,
                b: 6,
            },
            Op::MaskPush { cond: 13, skip: 13 },
            Op::MaskedMov { dst: 12, src: 8 },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 12,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 9,
            },
            Op::LoopEnd { target: 8 },
            Op::Mov { dst: 20, src: 11 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(6, 8.0), (7, 0.0), (8, 2.0), (9, 1.0)],
            Vec::new(),
        );
        let converted = convert(&raw.ops);
        assert!(
            converted.iter().any(|op| matches!(op, Op::Select { .. })),
            "the loop-local if should convert: {converted:?}"
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn if_convert_refuses_a_loop_local_if_feeding_an_unmasked_write() {
        // for (i < fx) { t = fx; if (t < 8) t = 2; u = t + 1; i++; } out = u;
        // `u` is read after the loop, so an exited lane must keep its own `t`, not the Select's.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 14, src: 0 },
            Op::LoopLt {
                a: 10,
                b: 14,
                exit: 16,
            },
            Op::Mov { dst: 12, src: 0 },
            Op::Lt {
                dst: 13,
                a: 12,
                b: 6,
            },
            Op::MaskPush { cond: 13, skip: 12 },
            Op::MaskedMov { dst: 12, src: 8 },
            Op::MaskPop,
            Op::Add {
                dst: 15,
                a: 12,
                b: 9,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 9,
            },
            Op::LoopEnd { target: 7 },
            Op::Mov { dst: 20, src: 15 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(6, 8.0), (7, 0.0), (8, 2.0), (9, 1.0)],
            Vec::new(),
        );
        let converted = convert(&raw.ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 13, .. })),
            "the if must stay a mask when an unmasked op reads its dst: {converted:?}"
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn if_convert_refuses_a_loop_local_if_feeding_a_sample() {
        // for (i...) { t = x; if (c) t = y; s = texture2D(tex, t); acc += s; }
        // A sampler derives mip LOD across the 2x2 quad, so an exited lane's `t` would leak.
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 10 },
            Op::Mov { dst: 4, src: 0 },
            Op::Lt { dst: 5, a: 0, b: 6 },
            Op::MaskPush { cond: 5, skip: 5 },
            Op::MaskedMov { dst: 4, src: 7 },
            Op::MaskPop,
            Op::Sample2D {
                dst: 8,
                sampler: 0,
                u: 4,
                v: 4,
            },
            Op::MaskedAdd { dst: 2, a: 2, b: 8 },
            Op::MaskedAdd { dst: 3, a: 3, b: 9 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 2 },
        ];
        let converted = convert(&ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
            "a tainted register feeding a sampler must stay masked: {converted:?}"
        );
    }

    #[test]
    fn if_convert_fires_on_compiled_glsl() {
        let vs = "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = r#"
            precision mediump float;
            void main() {
                float c = 0.25;
                if (gl_FragCoord.x > 0.5) { c = 0.75; }
                gl_FragColor = vec4(c, c, c, 1.0);
            }
        "#;
        let program =
            crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl1, &[])
                .expect("compiles");
        assert!(
            program
                .fs
                .ops
                .iter()
                .any(|op| matches!(op, Op::Select { .. })),
            "the tiny if should lower to a Select: {:?}",
            program.fs.ops
        );
    }

    #[test]
    fn prunes_dead_uniform_and_const_inits() {
        // 21 uniforms with one live: the 20 dead ones must not pin a register each.
        let mut ops = vec![
            Op::LoadInput { dst: 21, slot: 0 },
            Op::LoadInput { dst: 22, slot: 1 },
            Op::LoadInput { dst: 23, slot: 2 },
        ];
        ops.extend(stores(20));
        let uniforms: Vec<(u16, u16)> = (0..21u16).map(|r| (r, r)).collect();
        let mut values = [0.0f32; 21];
        values[20] = 0.5;
        let raw = frag(ops, 24, Vec::new(), uniforms);
        let optimized = differential(raw, &values, &varyings(), Lane16::all_ones(), None);
        assert_eq!(
            optimized.uniform_inits.len(),
            1,
            "{:?}",
            optimized.uniform_inits
        );
        assert!(
            optimized.num_regs <= 8,
            "dead uniforms pinned {} registers",
            optimized.num_regs
        );

        // 20 dead constants plus four live consecutive uniforms still classify as a color.
        let consts: Vec<(u16, f32)> = (0..20u16).map(|r| (r, r as f32 + 1.0)).collect();
        let uniforms: Vec<(u16, u16)> = (0..4u16).map(|k| (20 + k, 3 + k)).collect();
        let raw = frag(stores(20), 24, consts, uniforms);
        let optimized = differential(
            raw,
            &[0.0, 0.0, 0.0, 0.1, 0.2, 0.3, 0.4],
            &varyings(),
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized.const_inits.is_empty(),
            "{:?}",
            optimized.const_inits
        );
        assert_eq!(
            optimized.reflection.trivial,
            Some(TrivialFragment::UniformColor { uniform_offset: 3 })
        );
        assert!(
            optimized.num_regs <= 8,
            "dead constants pinned {} registers",
            optimized.num_regs
        );
    }

    #[test]
    fn propagates_cross_block_copies_and_coalesces_moves() {
        // t = v0 * u0; out.g = t + 1; s = t; if (v0 < 3) out.r = s else out.r = 1;
        // u = v0 < 3 ? 1 : 3; w = u; out.a = v1 < 3 ? 1 : 0.
        // Both conditions diverge across lanes, and both copies are read only across a merge.
        let mut body = vec![
            Op::Mul {
                dst: 13,
                a: 1,
                b: 8,
            },
            Op::Add {
                dst: 21,
                a: 13,
                b: 6,
            },
            Op::Mov { dst: 15, src: 13 },
            Op::Lt {
                dst: 12,
                a: 1,
                b: 5,
            },
            Op::MaskPush { cond: 12, skip: 15 },
            Op::MaskedMov { dst: 20, src: 15 },
            Op::MaskedMov { dst: 14, src: 6 },
            Op::MaskElse { skip: 15 },
            Op::MaskedMov { dst: 20, src: 6 },
            Op::MaskedMov { dst: 14, src: 5 },
            Op::MaskPop,
            Op::Mov { dst: 22, src: 14 },
            Op::Lt {
                dst: 17,
                a: 2,
                b: 5,
            },
            Op::MaskPush { cond: 17, skip: 22 },
            Op::MaskedMov { dst: 23, src: 13 },
            Op::MaskElse { skip: 22 },
            Op::MaskedMov { dst: 23, src: 7 },
            Op::MaskPop,
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 3.0), (6, 1.0), (7, 0.0)],
            vec![(8, 0)],
        );
        let before = raw
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Mov { .. }))
            .count();
        let optimized = differential(raw, &[0.25], &varyings(), Lane16::all_ones(), None);
        let after = optimized
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Mov { .. }))
            .count();
        assert_eq!(after, 0, "copies should collapse: {:?}", optimized.ops);
        assert_eq!(before, 2, "the input declares two copies");
    }

    #[test]
    fn keeps_a_copy_of_a_value_a_loop_later_mutates() {
        // t = acc; for (i = 0; i < 3; i++) acc += 1; out.rg = t + 1, t.
        // Propagating `acc` into `t` would read the mutated value after the loop.
        let mut body = vec![
            Op::LoadInput { dst: 10, slot: 0 },
            Op::Mov { dst: 11, src: 10 },
            Op::Mov { dst: 12, src: 7 },
            Op::LoopLt {
                a: 12,
                b: 5,
                exit: 12,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 6,
            },
            Op::MaskedAdd {
                dst: 12,
                a: 12,
                b: 6,
            },
            Op::LoopEnd { target: 8 },
            Op::Add {
                dst: 20,
                a: 11,
                b: 6,
            },
            Op::Mov { dst: 21, src: 11 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 3.0), (6, 1.0), (7, 0.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        let (out, _) = run_fragment(&optimized, &[], &varyings(), Lane16::all_ones());
        for i in 0..16 {
            let t = i as f32 * 0.5;
            assert_eq!(out[0][0].to_array()[i], t + 1.0, "lane {i} red");
            assert_eq!(out[0][1].to_array()[i], t, "lane {i} green");
        }
    }

    #[test]
    fn dedupe_setup_ops_reuses_duplicate_expressions_and_copies() {
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![
                Op::Add {
                    dst: 10,
                    a: 0,
                    b: 1,
                },
                Op::Add {
                    dst: 11,
                    a: 0,
                    b: 1,
                },
                Op::Mov { dst: 12, src: 10 },
            ],
            ops: vec![
                Op::StoreOutput { slot: 0, src: 11 },
                Op::StoreOutput { slot: 1, src: 12 },
            ],
            num_regs: 13,
            const_inits: Vec::new(),
            uniform_inits: vec![(0, 0), (1, 1)],
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.setup_ops.len(), 1, "{:?}", shader.setup_ops);
        assert!(
            matches!(shader.setup_ops[0], Op::Add { dst: 10, .. }),
            "{:?}",
            shader.setup_ops
        );
        assert!(shader
            .ops
            .iter()
            .all(|op| matches!(op, Op::StoreOutput { src: 10, .. })));

        // A source that `ops` overwrites later must keep its own setup copy.
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![Op::Mov { dst: 10, src: 20 }],
            ops: vec![
                Op::Mov { dst: 20, src: 0 },
                Op::StoreOutput { slot: 0, src: 10 },
            ],
            num_regs: 21,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.setup_ops.len(), 1, "{:?}", shader.setup_ops);
        assert!(shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::StoreOutput { src: 10, .. })));

        // A source a later setup op rewrites must keep its own setup copy too.
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![Op::Mov { dst: 10, src: 20 }, Op::Mov { dst: 20, src: 0 }],
            ops: vec![Op::StoreOutput { slot: 0, src: 10 }],
            num_regs: 21,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.setup_ops.len(), 2, "{:?}", shader.setup_ops);
    }

    fn compare_batches(plain: &CompiledShader, optimized: &CompiledShader, uniforms: &[f32]) {
        let mut a = ShaderVm::new();
        let mut b = ShaderVm::new();
        a.init_draw(plain, uniforms, &NullSampler);
        b.init_draw(optimized, uniforms, &NullSampler);
        for batch in 0..3 {
            let inputs = [lanes(|i| i as f32 + batch as f32)];
            let mut x = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut y = x;
            let args = (&NullSampler, &frag_builtins(), &inputs, Lane16::all_ones());
            let am = a.exec_fragment(plain, uniforms, args.0, args.1, args.2, args.3, &mut x);
            let bm = b.exec_fragment(optimized, uniforms, args.0, args.1, args.2, args.3, &mut y);
            assert_eq!(bits(am), bits(bm));
            for slot in 0..MAX_MRT_OUTPUTS {
                for channel in 0..4 {
                    assert_eq!(
                        bits(x[slot][channel]),
                        bits(y[slot][channel]),
                        "batch {batch}"
                    );
                }
            }
        }
    }

    #[test]
    fn setup_ops_const_fold_and_cse_shrink_regs() {
        let plain = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![
                Op::Sin { dst: 4, src: 0 },
                Op::Div { dst: 5, a: 4, b: 1 },
                Op::Mul { dst: 6, a: 5, b: 1 },
                Op::Add { dst: 7, a: 6, b: 2 },
                Op::Add { dst: 8, a: 6, b: 2 },
            ],
            ops: vec![
                Op::StoreOutput { slot: 0, src: 7 },
                Op::StoreOutput { slot: 1, src: 8 },
            ],
            num_regs: 9,
            const_inits: vec![(0, 0.7), (1, 3.0)],
            uniform_inits: vec![(2, 0)],
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut optimized = plain.clone();
        super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
        super::allocate_registers(&mut optimized);
        assert_eq!(optimized.setup_ops.len(), 1);
        assert!(optimized.num_regs < plain.num_regs);
        compare_batches(&plain, &optimized, &[0.3]);
    }

    #[test]
    fn setup_ops_dead_temps_reused_by_body_across_multiple_batches() {
        let mut setup_ops = Vec::new();
        for i in 0..20 {
            setup_ops.push(Op::Add {
                dst: 2 + i,
                a: if i == 0 { 0 } else { 1 + i },
                b: 1,
            });
        }
        setup_ops.push(Op::Mul {
            dst: 22,
            a: 21,
            b: 1,
        });
        let plain = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops,
            ops: vec![
                Op::LoadInput { dst: 23, slot: 0 },
                Op::Add {
                    dst: 24,
                    a: 23,
                    b: 21,
                },
                Op::Mul {
                    dst: 25,
                    a: 24,
                    b: 22,
                },
                Op::StoreOutput { slot: 0, src: 25 },
            ],
            num_regs: 26,
            const_inits: Vec::new(),
            uniform_inits: vec![(0, 0), (1, 1)],
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut optimized = plain.clone();
        super::allocate_registers(&mut optimized);
        assert!(optimized.num_regs < 10, "{}", optimized.num_regs);
        compare_batches(&plain, &optimized, &[0.5, 1.25]);
    }

    #[test]
    fn setup_folding_respects_initialization_order() {
        let plain = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![Op::Add { dst: 2, a: 0, b: 1 }],
            ops: vec![Op::StoreOutput { slot: 0, src: 2 }],
            num_regs: 3,
            const_inits: vec![(0, 1.0), (0, 2.0), (1, 3.0)],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut optimized = plain.clone();
        super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
        super::allocate_registers(&mut optimized);
        compare_batches(&plain, &optimized, &[]);
    }

    #[test]
    fn setup_cse_preserves_min_operand_order_for_signed_zero() {
        let plain = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![
                Op::Min { dst: 2, a: 0, b: 1 },
                Op::Min { dst: 3, a: 1, b: 0 },
            ],
            ops: vec![
                Op::StoreOutput { slot: 0, src: 2 },
                Op::StoreOutput { slot: 1, src: 3 },
            ],
            num_regs: 4,
            const_inits: Vec::new(),
            uniform_inits: vec![(0, 0), (1, 1)],
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut optimized = plain.clone();
        super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
        super::allocate_registers(&mut optimized);
        compare_batches(&plain, &optimized, &[0.0, -0.0]);
    }

    #[test]
    fn setup_scratch_does_not_overwrite_body_value_from_previous_draw() {
        let plain = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: vec![Op::Add { dst: 1, a: 0, b: 0 }],
            ops: vec![
                Op::StoreOutput { slot: 0, src: 2 },
                Op::Mov { dst: 2, src: 0 },
            ],
            num_regs: 3,
            const_inits: Vec::new(),
            uniform_inits: vec![(0, 0)],
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut optimized = plain.clone();
        super::allocate_registers(&mut optimized);
        let mut a = ShaderVm::new();
        let mut b = ShaderVm::new();
        for uniform in [1.0, 4.0] {
            let values = [uniform];
            a.init_draw(&plain, &values, &NullSampler);
            b.init_draw(&optimized, &values, &NullSampler);
            let mut x = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut y = x;
            a.exec_fragment(
                &plain,
                &values,
                &NullSampler,
                &frag_builtins(),
                &[],
                Lane16::all_ones(),
                &mut x,
            );
            b.exec_fragment(
                &optimized,
                &values,
                &NullSampler,
                &frag_builtins(),
                &[],
                Lane16::all_ones(),
                &mut y,
            );
            assert_eq!(bits(x[0][0]), bits(y[0][0]));
        }
    }

    #[test]
    fn deduplicates_repeated_constant_vector_setups() {
        // Eight copies of the same (0, 1, 0) vector, each read by one Dot3.
        let mut body = Vec::new();
        for i in 0..8u16 {
            let base = 10 + i * 3;
            body.push(Op::Mov { dst: base, src: 5 });
            body.push(Op::Mov {
                dst: base + 1,
                src: 6,
            });
            body.push(Op::Mov {
                dst: base + 2,
                src: 7,
            });
            body.push(Op::Dot3 {
                dst: 60 + i,
                a: 1,
                b: base,
            });
            body.push(Op::Add {
                dst: 100,
                a: 100,
                b: 60 + i,
            });
        }
        body.extend(stores(100));
        let raw = frag(
            with_prologue(body),
            110,
            vec![
                (5, 0.0),
                (6, 1.0),
                (7, 0.0),
                (100, 0.0),
                (101, 0.5),
                (102, 0.25),
                (103, 1.0),
            ],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.setup_ops.len() <= 1,
            "setup_ops exploded: {:?}",
            optimized.setup_ops
        );
        assert!(
            optimized.num_regs < 20,
            "registers not deduplicated: {}",
            optimized.num_regs
        );
        assert!(
            optimized
                .ops
                .iter()
                .all(|op| !matches!(op, Op::Dot3 { .. })),
            "the (0, 1, 0) dots should fold: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn drops_dead_stores_in_a_straight_line_block() {
        let ops = vec![
            Op::Mov { dst: 2, src: 0 },
            Op::Mov { dst: 2, src: 1 },
            Op::StoreOutput { slot: 0, src: 2 },
        ];
        let out = super::eliminate_dead_stores(ops, 4, &mut super::Scratch::default());
        assert_eq!(
            out,
            vec![
                Op::Mov { dst: 2, src: 1 },
                Op::StoreOutput { slot: 0, src: 2 }
            ]
        );

        // A read before the overwrite keeps the earlier definition.
        let ops = vec![
            Op::Mov { dst: 2, src: 0 },
            Op::Add { dst: 3, a: 2, b: 1 },
            Op::Mov { dst: 2, src: 1 },
            Op::StoreOutput { slot: 0, src: 3 },
        ];
        assert_eq!(
            super::eliminate_dead_stores(ops.clone(), 4, &mut super::Scratch::default()),
            ops
        );

        // A masked write reads the old destination, so the earlier definition stays live.
        let ops = vec![
            Op::Mov { dst: 2, src: 0 },
            Op::MaskedMov { dst: 2, src: 1 },
            Op::StoreOutput { slot: 0, src: 2 },
        ];
        assert_eq!(
            super::eliminate_dead_stores(ops.clone(), 4, &mut super::Scratch::default()),
            ops
        );
    }

    #[test]
    fn a_copy_the_allocator_makes_redundant_is_dropped() {
        // A product chain whose links die as they are consumed, so allocation hands one slot to
        // all of them. Rewriting a consumed link then leaves a copy the next write overwrites.
        let chain = |dead: bool| {
            let mut body = vec![
                Op::Add {
                    dst: 20,
                    a: 1,
                    b: 2,
                },
                Op::Add {
                    dst: 21,
                    a: 20,
                    b: 3,
                },
                Op::Add {
                    dst: 22,
                    a: 21,
                    b: 4,
                },
            ];
            if dead {
                body.push(Op::Mov { dst: 20, src: 1 });
            }
            body.extend([
                Op::Add {
                    dst: 23,
                    a: 22,
                    b: 1,
                },
                Op::Mul {
                    dst: 24,
                    a: 23,
                    b: 2,
                },
                Op::Mul {
                    dst: 25,
                    a: 24,
                    b: 3,
                },
                Op::Mul {
                    dst: 26,
                    a: 25,
                    b: 4,
                },
                Op::Mov { dst: 40, src: 26 },
                Op::Mov { dst: 41, src: 1 },
                Op::Mov { dst: 42, src: 2 },
                Op::Mov { dst: 43, src: 3 },
            ]);
            body.extend(stores(40));
            frag(with_prologue(body), 44, Vec::new(), Vec::new())
        };
        let dead = differential(chain(true), &[], &varyings(), Lane16::all_ones(), None);
        let clean = differential(chain(false), &[], &varyings(), Lane16::all_ones(), None);
        assert_eq!(
            dead.ops.len(),
            clean.ops.len(),
            "the redundant copy still costs an op: {:?}",
            dead.ops
        );
        // `allocate_registers` gives a dead register's slot to the next value, so the copy's
        // destination is overwritten in its own block; the body must already have been pruned.
        let pruned = super::eliminate_dead_stores(
            dead.ops.clone(),
            dead.num_regs,
            &mut super::Scratch::default(),
        );
        assert_eq!(
            pruned.len(),
            dead.ops.len(),
            "a dead copy survived: {:?}",
            dead.ops
        );
    }

    #[test]
    fn eliminates_a_dead_chain_in_one_sweep() {
        let mut ops = vec![Op::Add {
            dst: 10,
            a: 1,
            b: 2,
        }];
        for r in 11..210u16 {
            ops.push(Op::Add {
                dst: r,
                a: r - 1,
                b: 2,
            });
        }
        ops.push(Op::StoreOutput { slot: 0, src: 3 });
        let out = super::eliminate_dead_ops(ops.clone(), 220, &mut super::RegRefs::default());
        assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 3 }]);

        // Reading the chain's last link keeps every link alive.
        let mut live = ops;
        *live.last_mut().unwrap() = Op::StoreOutput { slot: 0, src: 209 };
        assert_eq!(
            super::eliminate_dead_ops(live.clone(), 220, &mut super::RegRefs::default()),
            live
        );
    }

    #[test]
    fn copy_alias_survives_unrelated_writes() {
        let mut ops = vec![Op::Mov { dst: 10, src: 5 }];
        for r in 11..210u16 {
            ops.push(Op::Add {
                dst: r,
                a: r - 1,
                b: 6,
            });
        }
        ops.push(Op::Add {
            dst: 2,
            a: 10,
            b: 6,
        });
        ops.push(Op::StoreOutput { slot: 0, src: 2 });
        super::propagate_copies(&mut ops, &mut super::Scratch::default());
        let dup = ops.len() - 2;
        assert!(matches!(ops[dup], Op::Add { a: 5, .. }), "{:?}", ops[dup]);

        // Writing the source ends the alias, so the later read keeps its own register.
        let mut ops = vec![Op::Mov { dst: 10, src: 5 }];
        for r in 11..210u16 {
            ops.push(Op::Add {
                dst: r,
                a: r - 1,
                b: 6,
            });
        }
        ops.push(Op::Mov { dst: 5, src: 7 });
        ops.push(Op::Add {
            dst: 2,
            a: 10,
            b: 6,
        });
        ops.push(Op::StoreOutput { slot: 0, src: 2 });
        super::propagate_copies(&mut ops, &mut super::Scratch::default());
        let dup = ops.len() - 2;
        assert!(matches!(ops[dup], Op::Add { a: 10, .. }), "{:?}", ops[dup]);
    }

    #[test]
    fn cse_keeps_an_expression_available_across_unrelated_writes() {
        let mut ops = vec![Op::Add {
            dst: 10,
            a: 5,
            b: 6,
        }];
        for r in 11..210u16 {
            ops.push(Op::Add {
                dst: r,
                a: r - 1,
                b: 7,
            });
        }
        ops.push(Op::Add { dst: 2, a: 5, b: 6 });
        ops.push(Op::StoreOutput { slot: 0, src: 2 });
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        let dup = ops.len() - 2;
        assert!(
            matches!(ops[dup], Op::Mov { dst: 2, src: 10 }),
            "{:?}",
            ops[dup]
        );

        // A write to an input drops the entry, so the duplicate is recomputed.
        let mut ops = vec![Op::Add {
            dst: 10,
            a: 5,
            b: 6,
        }];
        for r in 11..210u16 {
            ops.push(Op::Add {
                dst: r,
                a: r - 1,
                b: 7,
            });
        }
        ops.push(Op::Mov { dst: 5, src: 8 });
        ops.push(Op::Add { dst: 2, a: 5, b: 6 });
        ops.push(Op::StoreOutput { slot: 0, src: 2 });
        let regs = super::max_reg(&ops);
        super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
        let dup = ops.len() - 2;
        assert!(matches!(ops[dup], Op::Add { dst: 2, .. }), "{:?}", ops[dup]);
    }

    #[test]
    fn drops_a_vector_move_overwritten_in_the_same_block() {
        let ops = vec![
            Op::VecMov {
                count: 4,
                dst: 10,
                src: 5,
            },
            Op::VecMov {
                count: 4,
                dst: 10,
                src: 1,
            },
            Op::StoreOutput { slot: 0, src: 10 },
        ];
        let out = super::eliminate_dead_stores(ops, 20, &mut super::Scratch::default());
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0], Op::VecMov { src: 1, .. }), "{out:?}");
    }

    #[test]
    fn if_convert_handles_ifcmp_and_vector_masked_moves() {
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 9 },
            Op::Mov { dst: 4, src: 0 },
            Op::Mov { dst: 5, src: 0 },
            Op::Mov { dst: 6, src: 0 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 0,
                b: 7,
                skip: 6,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 4,
                src: 8,
            },
            Op::MaskPop,
            Op::MaskedAdd { dst: 2, a: 2, b: 4 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 2 },
        ];
        let converted = convert(&ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "{converted:?}"
        );
        assert!(
            !converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
            "{converted:?}"
        );
        assert!(
            !converted.iter().any(|op| matches!(op, Op::MaskPush { .. })),
            "{converted:?}"
        );
    }

    #[test]
    fn if_convert_refuses_a_vector_if_read_after_the_loop() {
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 10 },
            Op::Mov { dst: 4, src: 0 },
            Op::Mov { dst: 5, src: 0 },
            Op::Mov { dst: 6, src: 0 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 0,
                b: 7,
                skip: 6,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 4,
                src: 8,
            },
            Op::MaskPop,
            Op::MaskedAdd { dst: 2, a: 2, b: 4 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 4 },
        ];
        let converted = convert(&ops);
        assert!(
            converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
            "the vector if must stay a mask when its destination escapes: {converted:?}"
        );
    }

    #[test]
    fn if_convert_refuses_a_vector_if_without_a_prior_write() {
        let ops = vec![
            Op::LoopPush { cond: 1, exit: 8 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 0,
                b: 7,
                skip: 5,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 4,
                src: 8,
            },
            Op::MaskPop,
            Op::MaskedAdd { dst: 2, a: 2, b: 4 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 20, src: 2 },
        ];
        let converted = convert(&ops);
        assert!(
            converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
            "a destination without a prior unconditional write must stay masked: {converted:?}"
        );
    }

    #[test]
    fn ifcmp_loop_conversion_matches_the_unoptimized_shader() {
        // for (i = 0; i < fx; i++) { s = fx; best = fx; if (s > 8.0) best = 2.0; acc += best; }
        // Targets are absolute: `with_prologue` prepends five ops to the body.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 14, src: 0 },
            Op::LoopLt {
                a: 10,
                b: 14,
                exit: 16,
            },
            Op::Mov { dst: 12, src: 0 },
            Op::Mov { dst: 11, src: 0 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 12,
                b: 6,
                skip: 12,
            },
            Op::MaskedMov { dst: 11, src: 8 },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 11,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 7 },
            Op::Mov { dst: 20, src: 9 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .all(|op| !matches!(op, Op::IfCmp { .. })),
            "the loop-local IfCmp should convert: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Select { .. })),
            "expected a Select: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn vector_select_loop_conversion_matches_the_unoptimized_shader() {
        // for (i = 0; i < fx; i++) { v = vec3(fx); if (v.x > 8.0) v = c; acc += v.x; }
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 14, src: 0 },
            Op::LoopLt {
                a: 10,
                b: 14,
                exit: 20,
            },
            Op::Mov { dst: 11, src: 0 },
            Op::Mov { dst: 12, src: 0 },
            Op::Mov { dst: 13, src: 0 },
            Op::Lt {
                dst: 15,
                a: 11,
                b: 6,
            },
            Op::MaskPush { cond: 15, skip: 14 },
            Op::VecMaskedMov {
                count: 3,
                dst: 11,
                src: 8,
            },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 11,
            },
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 12,
            },
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 13,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 7 },
            Op::Mov { dst: 20, src: 9 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.0), (10, 0.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "the loop-local vector if should convert: {:?}",
            optimized.ops
        );
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMaskedMov { .. })),
            "the vector masked move should be gone: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn if_convert_unlocks_a_raymarch_loop_and_fuses_fmsub() {
        // p = fx; tmp = 2*p; best = v0; s = p.y;
        // if (s1 > s) { s = s1; best = v1; } if (s2 > s) { s = s2; best = v2; }
        // p = tmp - best; acc += dot(p, p); i++;
        let mut body = vec![
            Op::Mov { dst: 9, src: 7 },
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 11, src: 0 },
            Op::Mov { dst: 23, src: 4 },
            Op::Mov { dst: 24, src: 1 },
            Op::Mov { dst: 25, src: 2 },
            Op::Mov { dst: 27, src: 3 },
            Op::Mov { dst: 28, src: 4 },
            Op::Mov { dst: 29, src: 1 },
            Op::LoopLt {
                a: 10,
                b: 11,
                exit: 36,
            },
            Op::Mov { dst: 12, src: 0 },
            Op::Mov { dst: 13, src: 0 },
            Op::Mov { dst: 14, src: 7 },
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 15,
                a: 12,
                s: 30,
            },
            Op::Mov { dst: 18, src: 1 },
            Op::Mov { dst: 19, src: 2 },
            Op::Mov { dst: 20, src: 3 },
            Op::Mov { dst: 21, src: 13 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 6,
                b: 21,
                skip: 26,
            },
            Op::MaskedMov { dst: 21, src: 6 },
            Op::VecMaskedMov {
                count: 3,
                dst: 18,
                src: 23,
            },
            Op::MaskPop,
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 8,
                b: 21,
                skip: 30,
            },
            Op::MaskedMov { dst: 21, src: 8 },
            Op::VecMaskedMov {
                count: 3,
                dst: 18,
                src: 27,
            },
            Op::MaskPop,
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 12,
                a: 15,
                b: 18,
            },
            Op::Dot3 {
                dst: 34,
                a: 12,
                b: 12,
            },
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 34,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 14 },
            Op::Mov { dst: 40, src: 9 },
            Op::Mov { dst: 41, src: 7 },
            Op::Mov { dst: 42, src: 7 },
            Op::Mov { dst: 43, src: 7 },
        ];
        body.extend(stores(40));
        let raw = frag(
            with_prologue(body),
            44,
            vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 9.0), (30, 2.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. } | Op::MaskPop)),
            "every if should convert: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "expected a vec3 Select: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecFmsubS { count: 3, .. })),
            "expected a vec3 fmsub: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn keeps_an_ifcmp_masked_when_its_destination_escapes() {
        // The same loop, but `best` is read after the loop: converting would corrupt exited lanes.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 14, src: 0 },
            Op::LoopLt {
                a: 10,
                b: 14,
                exit: 16,
            },
            Op::Mov { dst: 12, src: 0 },
            Op::Mov { dst: 11, src: 0 },
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 12,
                b: 6,
                skip: 12,
            },
            Op::MaskedMov { dst: 11, src: 8 },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 9,
                a: 9,
                b: 11,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 7 },
            Op::Mov { dst: 20, src: 11 },
            Op::Mov { dst: 21, src: 9 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::IfCmp { .. })),
            "an escaping destination must keep the mask: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn folds_constant_axis_dot3() {
        let mut body = vec![
            Op::Dot3 {
                dst: 10,
                a: 1,
                b: 30,
            },
            Op::Dot3 {
                dst: 11,
                a: 1,
                b: 33,
            },
            Op::Dot3 {
                dst: 12,
                a: 1,
                b: 36,
            },
            Op::Dot3 {
                dst: 13,
                a: 1,
                b: 39,
            },
        ];
        body.extend(stores(10));
        let consts = vec![
            (30, 0.0),
            (31, 1.0),
            (32, 0.0),
            (33, 1.0),
            (34, 0.0),
            (35, 0.0),
            (36, -1.0),
            (37, 0.0),
            (38, 0.0),
            (39, 2.0),
            (40, 0.0),
            (41, 0.0),
        ];
        let raw = frag(with_prologue(body), 50, consts, Vec::new());
        // Keep every lane positive so the `-1.0` lane does not distinguish `-0.0` from `+0.0`.
        let inputs: Vec<Lane16> = (0..4)
            .map(|s| lanes(|i| i as f32 * 0.5 + 1.0 + s as f32))
            .collect();
        let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .all(|op| !matches!(op, Op::Dot3 { .. })),
            "every axis-aligned dot should fold: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn keeps_a_dot3_with_two_nonzero_constants() {
        let mut body = vec![Op::Dot3 {
            dst: 10,
            a: 1,
            b: 30,
        }];
        body.extend(stores(10));
        let consts = vec![
            (11, 0.5),
            (12, 0.25),
            (13, 1.0),
            (30, 1.0),
            (31, 2.0),
            (32, 0.0),
        ];
        let raw = frag(with_prologue(body), 40, consts, Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
            "a dot with two non-zero lanes must stay: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn coalesces_vector_fmadd_runs() {
        let mut body = vec![
            Op::MulAdd {
                dst: 20,
                a: 1,
                b: 5,
                c: 9,
            },
            Op::MulAdd {
                dst: 21,
                a: 2,
                b: 6,
                c: 10,
            },
            Op::MulAdd {
                dst: 22,
                a: 3,
                b: 7,
                c: 11,
            },
            Op::MulAdd {
                dst: 23,
                a: 4,
                b: 8,
                c: 12,
            },
        ];
        body.extend(stores(20));
        let consts = vec![
            (5, 1.5),
            (6, 2.0),
            (7, 3.0),
            (8, 4.0),
            (9, 0.5),
            (10, 0.25),
            (11, 0.125),
            (12, 0.0625),
        ];
        let raw = frag(with_prologue(body), 24, consts, Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecFmadd { count: 4, .. })),
            "expected a vec4 FMA: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn fuses_vector_multiply_subtract_into_fmsub() {
        let mut body = vec![
            Op::Mul {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Mul {
                dst: 11,
                a: 2,
                b: 5,
            },
            Op::Mul {
                dst: 12,
                a: 3,
                b: 5,
            },
            Op::Mul {
                dst: 13,
                a: 4,
                b: 5,
            },
            Op::Sub {
                dst: 20,
                a: 10,
                b: 6,
            },
            Op::Sub {
                dst: 21,
                a: 11,
                b: 7,
            },
            Op::Sub {
                dst: 22,
                a: 12,
                b: 8,
            },
            Op::Sub {
                dst: 23,
                a: 13,
                b: 9,
            },
        ];
        body.extend(stores(20));
        let consts = vec![(5, 2.0), (6, 0.5), (7, 0.25), (8, 0.125), (9, 0.0625)];
        let raw = frag(with_prologue(body), 24, consts, Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecFmsubS { count: 4, .. })),
            "expected a vec4 fmsub: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn folds_mul_add_constant_identities() {
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::MulAdd {
                    dst: 20,
                    a: 1,
                    b: 5,
                    c: 6,
                },
                Op::MulAdd {
                    dst: 21,
                    a: 1,
                    b: 2,
                    c: 7,
                },
                Op::MulAdd {
                    dst: 22,
                    a: 8,
                    b: 2,
                    c: 3,
                },
                Op::Mul {
                    dst: 23,
                    a: 1,
                    b: 9,
                },
                Op::MulAdd {
                    dst: 24,
                    a: 5,
                    b: 8,
                    c: 6,
                },
                Op::MulAdd {
                    dst: 25,
                    a: 1,
                    b: 6,
                    c: 2,
                },
            ],
            num_regs: 30,
            const_inits: vec![(5, 0.0), (6, 3.0), (7, 0.0), (8, 1.0), (9, -1.0)],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::fold_constants(&mut shader, &mut super::Scratch::default());
        assert!(
            matches!(shader.ops[0], Op::Mov { dst: 20, src: 6 }),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(
                shader.ops[1],
                Op::Mul {
                    dst: 21,
                    a: 1,
                    b: 2
                }
            ),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(
                shader.ops[2],
                Op::Add {
                    dst: 22,
                    a: 2,
                    b: 3
                }
            ),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(shader.ops[3], Op::Neg { dst: 23, src: 1 }),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(shader.ops[4], Op::Mov { dst: 24, src: 6 }),
            "{:?}",
            shader.ops
        );
        // A non-identity factor and non-zero addend must stay a fused multiply-add.
        assert!(
            matches!(shader.ops[5], Op::MulAdd { dst: 25, .. }),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn fuses_non_adjacent_multiply_subtract_in_one_block() {
        let ops = vec![
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 1,
                s: 5,
            },
            Op::Mov { dst: 20, src: 6 },
            Op::Add {
                dst: 21,
                a: 7,
                b: 8,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 11,
                a: 10,
                b: 3,
            },
        ];
        let out = fmsub_ops(ops.clone(), 32, vec![]);
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(
            matches!(
                out[2],
                Op::VecFmsubS {
                    count: 3,
                    dst: 11,
                    a: 1,
                    s: 5,
                    c: 3
                }
            ),
            "{out:?}"
        );

        // Writing the multiply's `a` between the pair keeps both ops.
        let mut blocked = ops.clone();
        blocked[2] = Op::Mov { dst: 1, src: 6 };
        let out = fmsub_ops(blocked, 32, vec![]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );

        // Reading the product between the pair keeps both ops too.
        let mut blocked = ops.clone();
        blocked[1] = Op::Mov { dst: 6, src: 10 };
        let out = fmsub_ops(blocked, 32, vec![]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );

        // Reading the product after the subtract keeps both ops: the product is still live.
        let mut live = ops.clone();
        live.push(Op::Add {
            dst: 12,
            a: 10,
            b: 9,
        });
        let out = fmsub_ops(live, 32, vec![]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn fuses_reversed_multiply_subtract_through_a_negated_constant() {
        // `x - a * s` is `a * -s + x`; `VecFmsubS` only computes `a * s - c`.
        let ops = vec![
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 1,
                s: 5,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 11,
                a: 3,
                b: 10,
            },
        ];
        let out = fmsub_ops(ops.clone(), 32, vec![(5, 289.0)]);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(
            matches!(out[0], Op::VecFmaddS { count: 3, dst: 11, a: 1, s, c: 3 } if s == 32),
            "{out:?}"
        );

        // A scalar that is neither a constant nor a uniform has no negated form to reuse.
        let out = fmsub_ops(ops, 32, vec![]);
        assert_eq!(out.len(), 2, "{out:?}");
    }

    #[test]
    fn reversed_fmsub_keeps_the_pair_when_the_product_stays_live() {
        let mul = Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 1,
            s: 5,
        };
        let sub = Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 11,
            a: 3,
            b: 10,
        };
        // A second reader of the product keeps the multiply.
        let out = fmsub_ops(
            vec![
                mul,
                sub,
                Op::Add {
                    dst: 12,
                    a: 10,
                    b: 4,
                },
            ],
            32,
            vec![(5, 289.0)],
        );
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
        // A write to the multiply's vector factor between the pair keeps both ops too.
        let out = fmsub_ops(
            vec![mul, Op::Mov { dst: 1, src: 6 }, sub],
            32,
            vec![(5, 289.0)],
        );
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
        // An aliased destination would read lanes the fused op already wrote.
        let aliased = Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 2,
            a: 3,
            b: 10,
        };
        let out = fmsub_ops(vec![mul, aliased], 32, vec![(5, 289.0)]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
        // A reader in a later block keeps the multiply: the loop's back edge means the block
        // scan cannot prove the product dead.
        let looped = vec![
            Op::LoopPush { cond: 7, exit: 6 },
            mul,
            sub,
            Op::LoopEnd { target: 0 },
            Op::Add {
                dst: 30,
                a: 10,
                b: 4,
            },
        ];
        let out = fmsub_ops(looped, 32, vec![(5, 289.0)]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn mod289_reverse_fmsub_matches_the_unoptimized_shader() {
        // The `mod289` idiom is the reversed form: `x - floor(x * (1/289)) * 289`.
        let fs = r#"
            precision highp float;
            varying vec3 v_p;
            void main() {
                vec3 x = v_p * 1.7 + 0.3;
                vec3 y = x - floor(x * (1.0 / 289.0)) * 289.0;
                gl_FragColor = vec4(y, 1.0);
            }
        "#;
        let (raw, _) = compile_frag(fs);
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecFmaddS { count: 3, .. })),
            "expected the reversed fusion: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn coalesce_copy_chains_moves_the_producer_onto_the_copy() {
        // A three-lane copy out of a three-lane temporary; the copy is not the group's first
        // touch, so the allocator's own coalescing cannot merge it.
        let ops = vec![
            Op::LoadInput { dst: 1, slot: 0 },
            Op::LoadInput { dst: 2, slot: 1 },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                dst: 3,
                a: 1,
                b: 2,
            },
            Op::VecMov {
                count: 3,
                dst: 10,
                src: 3,
            },
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
        ];
        let mut shader = compiled_shader(ops.clone(), 13, vec![]);
        assert!(super::coalesce_copy_chains(&mut shader), "{:?}", shader.ops);
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            shader.ops
        );
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecBin { dst: 10, .. })),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn reversed_fmsub_negates_a_uniform_scalar_once_in_setup() {
        let ops = vec![
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 1,
                s: 5,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 11,
                a: 3,
                b: 10,
            },
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 20,
                a: 1,
                s: 5,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 21,
                a: 3,
                b: 20,
            },
        ];
        let mut shader = compiled_shader(ops, 32, vec![]);
        shader.uniform_inits.push((5, 0));
        super::fuse_vec_fmsub(&mut shader);
        assert!(
            matches!(shader.ops[..], [Op::VecFmaddS { .. }, Op::VecFmaddS { .. }]),
            "{:?}",
            shader.ops
        );
        // One `Neg` in setup feeds both sites.
        assert!(
            matches!(shader.setup_ops[..], [Op::Neg { src: 5, .. }]),
            "{:?}",
            shader.setup_ops
        );
        assert_eq!(shader.num_regs, 33);
    }

    #[test]
    fn coalesced_copy_chain_matches_the_unoptimized_shader() {
        // A three-lane copy of a temporary into registers the same lanes already read.
        let mut body = vec![
            Op::Mul {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Mul {
                dst: 11,
                a: 2,
                b: 5,
            },
            Op::Mul {
                dst: 12,
                a: 3,
                b: 5,
            },
            Op::Mov { dst: 20, src: 10 },
            Op::Mov { dst: 21, src: 11 },
            Op::Mov { dst: 22, src: 12 },
            Op::Add {
                dst: 30,
                a: 20,
                b: 6,
            },
            Op::Add {
                dst: 31,
                a: 21,
                b: 6,
            },
            Op::Add {
                dst: 32,
                a: 22,
                b: 6,
            },
        ];
        body.extend([
            Op::StoreOutput { slot: 0, src: 30 },
            Op::StoreOutput { slot: 1, src: 31 },
            Op::StoreOutput { slot: 2, src: 32 },
            Op::StoreOutput { slot: 3, src: 7 },
        ]);
        let raw = frag(
            with_prologue(body),
            40,
            vec![(5, 1.5), (6, 0.25), (7, 1.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { .. })),
            "the copy should be coalesced away: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn coalesce_copy_chains_refuses_live_sources_and_clobbered_destinations() {
        let body = |extra: Vec<Op>| {
            let mut ops = vec![
                Op::LoadInput { dst: 1, slot: 0 },
                Op::LoadInput { dst: 2, slot: 1 },
                Op::VecBin {
                    op: VecBinOp::Add,
                    count: 3,
                    dst: 3,
                    a: 1,
                    b: 2,
                },
            ];
            ops.extend(extra);
            ops.push(Op::VecMov {
                count: 3,
                dst: 10,
                src: 3,
            });
            ops.extend([
                Op::StoreOutput { slot: 0, src: 10 },
                Op::StoreOutput { slot: 1, src: 11 },
                Op::StoreOutput { slot: 2, src: 12 },
            ]);
            ops
        };
        // A second reader of the source keeps the copy.
        let ops = body(vec![Op::Add {
            dst: 20,
            a: 3,
            b: 2,
        }]);
        let mut shader = compiled_shader(ops, 21, vec![]);
        assert!(
            !super::coalesce_copy_chains(&mut shader),
            "{:?}",
            shader.ops
        );
        // A read of the destination before the copy keeps it: that read sees the old value.
        let ops = body(vec![Op::Add {
            dst: 20,
            a: 10,
            b: 2,
        }]);
        let mut shader = compiled_shader(ops, 21, vec![]);
        assert!(
            !super::coalesce_copy_chains(&mut shader),
            "{:?}",
            shader.ops
        );
        // A write to the destination before the copy keeps it.
        let ops = body(vec![Op::Mov { dst: 11, src: 2 }]);
        let mut shader = compiled_shader(ops, 21, vec![]);
        assert!(
            !super::coalesce_copy_chains(&mut shader),
            "{:?}",
            shader.ops
        );
        // A pinned constant source is never renamed.
        let ops = body(vec![]);
        let mut shader = compiled_shader(ops, 21, vec![(3, 0.5)]);
        assert!(
            !super::coalesce_copy_chains(&mut shader),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn if_convert_fires_after_vectorization_on_compiled_glsl() {
        // A raymarch loop whose per-iteration `best` is loop-local, so exited lanes never read it.
        let vs = "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = r#"
            precision mediump float;
            uniform vec3 v0;
            uniform vec3 v1;
            uniform vec3 v2;
            uniform float u_n;
            void main() {
                vec3 p = vec3(gl_FragCoord.x * 0.1, gl_FragCoord.y * 0.1, 0.0);
                for (float i = 0.0; i < u_n; i += 1.0) {
                    vec3 best = v0;
                    float s = p.y;
                    vec3 tmp = p * 2.0;
                    if (v1.x > s) { s = v1.x; best = v1; }
                    if (v2.x > s) { s = v2.x; best = v2; }
                    p = tmp - best;
                }
                gl_FragColor = vec4(p, 1.0);
            }
        "#;
        let program =
            crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl1, &[])
                .expect("compiles");
        assert!(
            !program
                .fs
                .ops
                .iter()
                .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. } | Op::MaskPop)),
            "the loop ifs should convert: {:?}",
            program.fs.ops
        );
        assert!(
            program
                .fs
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "conversion must run after vectorization: {:?}",
            program.fs.ops
        );
    }

    #[test]
    fn fmsub_fusion_refuses_aliasing_and_shared_intermediates() {
        let mul = Op::VecBinS {
            op: VecBinOp::Mul,
            count: 4,
            dst: 10,
            a: 1,
            s: 5,
        };
        let sub = Op::VecBin {
            op: VecBinOp::Sub,
            count: 4,
            dst: 20,
            a: 10,
            b: 6,
        };
        assert!(super::try_fuse_fmsub(mul, sub).is_some());

        // A partially overlapping `c` range would read a lane the fused op already wrote.
        let overlapping = Op::VecBin {
            op: VecBinOp::Sub,
            count: 4,
            dst: 20,
            a: 10,
            b: 19,
        };
        assert!(super::try_fuse_fmsub(mul, overlapping).is_none());

        // `c == tmp` reads the value the fused op no longer computes.
        let same = Op::VecBin {
            op: VecBinOp::Sub,
            count: 4,
            dst: 20,
            a: 10,
            b: 10,
        };
        assert!(super::try_fuse_fmsub(mul, same).is_none());

        // A shared intermediate must stay live for its other readers, even a non-base lane.
        let ops = vec![
            mul,
            Op::Add {
                dst: 11,
                a: 1,
                b: 2,
            },
            Op::Mov { dst: 30, src: 11 },
            sub,
        ];
        let out = fmsub_ops(ops, 32, vec![]);
        assert!(
            out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn loop_carried_accepts_block_local_temps_under_a_break_gate() {
        // for (i = 0; i < 4 && keep; i++) { q = vec3(fx, 0, 0); s = 0;
        //   if (q.x < 8) { q = c; s = 2; }       // depth 2, converts to selects
        //   if (q.x > 4) keep = false;           // depth 2 break gate
        //   if (keep) { tmp = q * 2; acc += max(q.x * 2, s) + tmp.y; } }
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 11, src: 7 },
            Op::Not { dst: 15, src: 7 },
            Op::LoopLtAnd {
                a: 10,
                b: 9,
                flag: 15,
                exit: 29,
            },
            Op::Mov { dst: 50, src: 0 },
            Op::Mov { dst: 51, src: 7 },
            Op::Mov { dst: 52, src: 7 },
            Op::Mov { dst: 16, src: 7 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 50,
                b: 6,
                skip: 16,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 50,
                src: 20,
            },
            Op::MaskedMov { dst: 16, src: 8 },
            Op::MaskPop,
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 50,
                b: 9,
                skip: 19,
            },
            Op::MaskedMov { dst: 15, src: 7 },
            Op::EndIfExit { flag: 15, skip: 26 },
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 30,
                a: 50,
                s: 8,
            },
            Op::Mul {
                dst: 35,
                a: 50,
                b: 8,
            },
            Op::Max {
                dst: 36,
                a: 35,
                b: 16,
            },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 36,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 30,
                a: 30,
                b: 25,
            },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 31,
            },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 8 },
            Op::Mov { dst: 40, src: 11 },
            Op::Mov { dst: 41, src: 11 },
            Op::Mov { dst: 42, src: 11 },
            Op::Mov { dst: 43, src: 11 },
        ];
        body.extend(stores(40));
        let consts = vec![
            (5, 1.0),
            (6, 8.0),
            (7, 0.0),
            (8, 2.0),
            (9, 4.0),
            (20, 0.5),
            (21, 0.25),
            (22, 0.125),
            (25, 1.5),
            (26, 1.25),
            (27, 1.125),
        ];
        let raw = frag(with_prologue(body), 56, consts, Vec::new());
        let converted = convert(&raw.ops);
        assert!(
            !converted
                .iter()
                .any(|op| matches!(op, Op::IfCmp { a: 50, b: 6, .. })),
            "the block-local depth-2 temporaries must not block conversion: {converted:?}"
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskPush { .. })),
            "the convertible if must become selects: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .filter(|op| matches!(op, Op::IfCmp { .. }))
                .count()
                == 1,
            "only the break gate stays a mask: {:?}",
            optimized.ops
        );
        // The break gate keeps one mask level, so its pop is the one that must survive.
        assert!(
            optimized
                .ops
                .iter()
                .filter(|op| matches!(op, Op::MaskPop))
                .count()
                == 1,
            "only the break gate's level is popped: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "expected a vec3 select: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecFmsubS { count: 3, .. })),
            "expected a vec3 fmsub: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn if_convert_refuses_a_depth_two_temp_read_after_the_mask_pop() {
        // The same loop, but `t1 = q.x * 2` is read after `MaskPop` at depth 1, so an exited lane
        // could observe a value the converted if produced for a different mask.
        let mut body = vec![
            Op::Mov { dst: 10, src: 7 },
            Op::Mov { dst: 11, src: 7 },
            Op::Not { dst: 15, src: 7 },
            Op::LoopLtAnd {
                a: 10,
                b: 9,
                flag: 15,
                exit: 26,
            },
            Op::Mov { dst: 50, src: 0 },
            Op::Mov { dst: 51, src: 7 },
            Op::Mov { dst: 52, src: 7 },
            Op::Mov { dst: 16, src: 7 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 50,
                b: 6,
                skip: 16,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 50,
                src: 20,
            },
            Op::MaskedMov { dst: 16, src: 8 },
            Op::MaskPop,
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 50,
                b: 9,
                skip: 19,
            },
            Op::MaskedMov { dst: 15, src: 7 },
            Op::EndIfExit { flag: 15, skip: 21 },
            Op::Mul {
                dst: 35,
                a: 50,
                b: 8,
            },
            Op::MaskPop,
            Op::Max {
                dst: 36,
                a: 35,
                b: 16,
            },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 36,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 5,
            },
            Op::LoopEnd { target: 8 },
            Op::Mov { dst: 40, src: 11 },
            Op::Mov { dst: 41, src: 11 },
            Op::Mov { dst: 42, src: 11 },
            Op::Mov { dst: 43, src: 11 },
        ];
        body.extend(stores(40));
        let consts = vec![
            (5, 1.0),
            (6, 8.0),
            (7, 0.0),
            (8, 2.0),
            (9, 4.0),
            (20, 0.5),
            (21, 0.25),
            (22, 0.125),
        ];
        let raw = frag(with_prologue(body), 56, consts, Vec::new());
        let converted = convert(&raw.ops);
        assert!(
            converted
                .iter()
                .any(|op| matches!(op, Op::IfCmp { a: 50, b: 6, .. })),
            "a depth-2 temp read after the pop must keep the if masked: {converted:?}"
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn folds_select_with_identical_arms_and_a_constant_condition() {
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::Select {
                    dst: 20,
                    cond: 1,
                    t: 2,
                    f: 2,
                },
                Op::Select {
                    dst: 21,
                    cond: 3,
                    t: 2,
                    f: 4,
                },
                Op::Select {
                    dst: 22,
                    cond: 5,
                    t: 2,
                    f: 4,
                },
                Op::Select {
                    dst: 23,
                    cond: 1,
                    t: 2,
                    f: 4,
                },
            ],
            num_regs: 24,
            const_inits: vec![(3, 0.0), (5, f32::from_bits(u32::MAX))],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::fold_constants(&mut shader, &mut super::Scratch::default());
        assert!(
            matches!(shader.ops[0], Op::Mov { dst: 20, src: 2 }),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(shader.ops[1], Op::Mov { dst: 21, src: 4 }),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(shader.ops[2], Op::Mov { dst: 22, src: 2 }),
            "{:?}",
            shader.ops
        );
        assert!(
            matches!(shader.ops[3], Op::Select { dst: 23, .. }),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn coalesces_adjacent_selects_into_a_vec_select() {
        let run = vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 30,
                f: 40,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 31,
                f: 41,
            },
            Op::Select {
                dst: 22,
                cond: 10,
                t: 32,
                f: 42,
            },
        ];
        let out = super::vectorize_runs(&run);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(
            matches!(
                out[0],
                Op::VecSelect {
                    count: 3,
                    dst: 20,
                    cond: 10,
                    t: 30,
                    f: 40
                }
            ),
            "{out:?}"
        );

        // A condition lane inside the destination range would be re-read after its own write.
        let clobbering = vec![
            Op::Select {
                dst: 20,
                cond: 21,
                t: 30,
                f: 40,
            },
            Op::Select {
                dst: 21,
                cond: 21,
                t: 31,
                f: 41,
            },
        ];
        assert_eq!(super::vectorize_runs(&clobbering).len(), 2);

        // Arms that are not contiguous ranges cannot become one vector read.
        let ragged = vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 30,
                f: 40,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 33,
                f: 41,
            },
        ];
        assert_eq!(super::vectorize_runs(&ragged).len(), 2);

        // Different conditions cannot share one select.
        let split = vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 30,
                f: 40,
            },
            Op::Select {
                dst: 21,
                cond: 11,
                t: 31,
                f: 41,
            },
        ];
        assert_eq!(super::vectorize_runs(&split).len(), 2);
    }

    #[test]
    fn coalesced_selects_match_the_unoptimized_shader() {
        let body = vec![
            Op::Lt {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Select {
                dst: 20,
                cond: 10,
                t: 1,
                f: 2,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 2,
                f: 3,
            },
            Op::Select {
                dst: 22,
                cond: 10,
                t: 3,
                f: 4,
            },
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 21 },
            Op::StoreOutput { slot: 2, src: 22 },
            Op::StoreOutput { slot: 3, src: 4 },
        ];
        let raw = frag(with_prologue(body), 24, Vec::new(), Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "expected one vec3 select: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn packs_constant_select_arms_into_contiguous_tuples() {
        let consts = vec![(8, 3.0), (24, 4.0), (52, 1.0), (100, 2.0)];
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::Select {
                    dst: 20,
                    cond: 10,
                    t: 52,
                    f: 8,
                },
                Op::Select {
                    dst: 21,
                    cond: 10,
                    t: 100,
                    f: 24,
                },
                Op::Select {
                    dst: 22,
                    cond: 10,
                    t: 8,
                    f: 8,
                },
            ],
            num_regs: 101,
            const_inits: consts.clone(),
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::pack_select_tuples(&mut shader);
        let out = super::vectorize_runs(&shader.ops);
        assert_eq!(out.len(), 1, "{out:?}");
        let Op::VecSelect {
            count: 3,
            dst: 20,
            cond: 10,
            t,
            f,
        } = out[0]
        else {
            panic!("{out:?}");
        };
        assert_eq!(shader.num_regs, 107, "{:?}", shader.const_inits);
        assert_eq!(
            shader.const_inits[4..].to_vec(),
            vec![
                (t, 1.0),
                (t + 1, 2.0),
                (t + 2, 3.0),
                (f, 3.0),
                (f + 1, 4.0),
                (f + 2, 3.0)
            ]
        );

        // An arm that is not a draw constant keeps the scalar selects.
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::Select {
                    dst: 20,
                    cond: 10,
                    t: 50,
                    f: 8,
                },
                Op::Select {
                    dst: 21,
                    cond: 10,
                    t: 100,
                    f: 24,
                },
            ],
            num_regs: 101,
            const_inits: consts,
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::pack_select_tuples(&mut shader);
        assert_eq!(shader.ops.len(), 2, "{:?}", shader.ops);
        assert_eq!(shader.num_regs, 101);

        // An arm that already reads consecutive registers needs no packing of its own.
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::Select {
                    dst: 25,
                    cond: 10,
                    t: 9,
                    f: 25,
                },
                Op::Select {
                    dst: 26,
                    cond: 10,
                    t: 13,
                    f: 26,
                },
                Op::Select {
                    dst: 27,
                    cond: 10,
                    t: 17,
                    f: 27,
                },
            ],
            num_regs: 40,
            const_inits: vec![(9, 1.0), (13, 2.0), (17, 3.0)],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::pack_select_tuples(&mut shader);
        let out = super::vectorize_runs(&shader.ops);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(
            matches!(
                out[0],
                Op::VecSelect {
                    count: 3,
                    dst: 25,
                    cond: 10,
                    t: 40,
                    f: 25
                }
            ),
            "{out:?}"
        );

        // A trailing select whose arms do not pack must not stop the packable prefix from fusing.
        let mut shader = CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops: vec![
                Op::Select {
                    dst: 20,
                    cond: 10,
                    t: 52,
                    f: 8,
                },
                Op::Select {
                    dst: 21,
                    cond: 10,
                    t: 100,
                    f: 24,
                },
                Op::Select {
                    dst: 22,
                    cond: 10,
                    t: 8,
                    f: 8,
                },
                Op::Select {
                    dst: 23,
                    cond: 10,
                    t: 50,
                    f: 8,
                },
            ],
            num_regs: 101,
            const_inits: vec![(8, 3.0), (24, 4.0), (52, 1.0), (100, 2.0)],
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        super::pack_select_tuples(&mut shader);
        let out = super::vectorize_runs(&shader.ops);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(
            matches!(
                out[0],
                Op::VecSelect {
                    count: 3,
                    dst: 20,
                    cond: 10,
                    ..
                }
            ),
            "{out:?}"
        );
        assert!(
            matches!(
                out[1],
                Op::Select {
                    dst: 23,
                    cond: 10,
                    ..
                }
            ),
            "{out:?}"
        );
    }

    #[test]
    fn packed_constant_select_arms_match_the_unoptimized_shader() {
        // `if (c) { p.x = 1.0; p.y = 2.0; p.z = 3.0; }` on a loop-local `vec3 p`. The three
        // constants are not consecutive registers, so the selects only coalesce after packing.
        let vs = "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = r#"
            precision mediump float;
            uniform float u_n;
            void main() {
                float a = 1.0;
                float d = 0.5;
                float b = 2.0;
                float e = 0.25;
                float c = 3.0;
                vec3 v = vec3(0.0);
                for (float i = 0.0; i < u_n; i += 1.0) {
                    vec3 p = vec3(0.0);
                    float s = gl_FragCoord.x;
                    if (s < 8.0) { p.x = a; p.y = b; p.z = c; }
                    v += p + vec3(s, 0.0, 0.0);
                }
                gl_FragColor = vec4(v.x, v.y, v.z, d + e);
            }
        "#;
        let vs_raw = crate::shader::glsl::compile_stage(
            vs,
            ShaderStage::Vertex,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("vertex compiles");
        let fs_raw = crate::shader::glsl::compile_stage(
            fs,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("fragment compiles");
        let linked = crate::shader::link::link_raw(vs_raw, fs_raw, &[]).expect("links");
        let optimized = differential(linked.fs, &[4.0], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
            "the component selects should coalesce after packing: {:?}",
            optimized.ops
        );
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Select { .. })),
            "no scalar select should survive: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn break_gate_loop_conversion_matches_the_unoptimized_shader() {
        // A `keep` flag guards the loop tail, so the tail sits under a nested mask level while the
        // loop-local if converts. Its depth-2 temporaries are only read in their own block.
        let vs = "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = r#"
            precision mediump float;
            uniform float u_n;
            void main() {
                float acc = 0.0;
                for (float i = 0.0; i < u_n; i += 1.0) {
                    float s = gl_FragCoord.x;
                    if (s < 8.0) { s = 2.0; }
                    bool keep = true;
                    if (s > 4.0) { keep = false; }
                    if (keep) {
                        float d = max(s * 2.0, s);
                        acc += d;
                    }
                }
                gl_FragColor = vec4(acc, 0.0, 0.0, 1.0);
            }
        "#;
        let vs_raw = crate::shader::glsl::compile_stage(
            vs,
            ShaderStage::Vertex,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("vertex compiles");
        let fs_raw = crate::shader::glsl::compile_stage(
            fs,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("fragment compiles");
        let linked = crate::shader::link::link_raw(vs_raw, fs_raw, &[]).expect("links");
        let optimized = differential(linked.fs, &[4.0], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. })),
            "the loop-local if under the break gate should convert: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Select { .. })),
            "expected a Select: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn propagates_a_vector_move_into_its_vector_readers() {
        let ops = vec![
            Op::VecMov {
                count: 3,
                dst: 30,
                src: 10,
            },
            Op::Dot3 {
                dst: 20,
                a: 30,
                b: 30,
            },
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 40,
                a: 30,
                s: 5,
            },
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 41,
                a: 40,
                b: 6,
            },
        ];
        let mut propagated = ops.clone();
        super::propagate_copies(&mut propagated, &mut super::Scratch::default());
        assert!(
            matches!(propagated[1], Op::Dot3 { a: 10, b: 10, .. }),
            "{propagated:?}"
        );
        assert!(
            matches!(propagated[2], Op::VecBinS { a: 10, .. }),
            "{propagated:?}"
        );
        let dead = super::eliminate_dead_ops(propagated, 64, &mut super::RegRefs::default());
        assert!(
            !dead.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{dead:?}"
        );

        // A write to any copied lane breaks the chain for the whole range.
        let mut blocked = ops.clone();
        blocked.insert(1, Op::Mov { dst: 11, src: 7 });
        super::propagate_copies(&mut blocked, &mut super::Scratch::default());
        assert!(
            matches!(blocked[2], Op::Dot3 { a: 30, b: 30, .. }),
            "{blocked:?}"
        );

        // A partially aliased range stays put rather than becoming a non-contiguous read.
        let mut partial = vec![
            Op::Mov { dst: 30, src: 10 },
            Op::Mov { dst: 31, src: 11 },
            Op::Dot3 {
                dst: 20,
                a: 30,
                b: 30,
            },
        ];
        super::propagate_copies(&mut partial, &mut super::Scratch::default());
        assert!(matches!(partial[2], Op::Dot3 { a: 30, .. }), "{partial:?}");

        // A contiguous range that would land inside the destination must stay put: this op writes
        // the very lanes the substituted read would then observe.
        let mut inside = vec![
            Op::Mov { dst: 22, src: 19 },
            Op::Mov { dst: 23, src: 20 },
            Op::Mov { dst: 24, src: 21 },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                dst: 20,
                a: 22,
                b: 30,
            },
        ];
        super::propagate_copies(&mut inside, &mut super::Scratch::default());
        assert!(matches!(inside[3], Op::VecBin { a: 22, .. }), "{inside:?}");
    }

    /// Register assignment for one unrolled directional-search reduction over `count` candidates.
    struct ReductionLayout {
        dir: u16,
        cand: u16,
        initial: u16,
        score: u16,
        running: u16,
        dot: u16,
        cond: u16,
        dst: u16,
        num_regs: u16,
    }

    fn reduction_layout(count: u16, initial_is_dst: bool) -> ReductionLayout {
        let dir = 0;
        let cand = dir + 3;
        if initial_is_dst {
            let score = cand + 3 * count;
            let running = score + 1;
            let dot = running + 1;
            let cond = dot + 1;
            let dst = cond + 1;
            ReductionLayout {
                dir,
                cand,
                initial: dst,
                score,
                running,
                dot,
                cond,
                dst,
                num_regs: dst + 3,
            }
        } else {
            let initial = cand + 3 * count;
            let score = initial + 3;
            let running = score + 1;
            let dot = running + 1;
            let cond = dot + 1;
            let dst = cond + 1;
            ReductionLayout {
                dir,
                cand,
                initial,
                score,
                running,
                dot,
                cond,
                dst,
                num_regs: dst + 3,
            }
        }
    }

    fn reduction_chain(layout: &ReductionLayout, count: u16, cmp: CmpOp) -> Vec<Op> {
        let mut ops = Vec::new();
        for k in 0..count {
            let cand = layout.cand + 3 * k;
            let prev = if k == 0 { layout.score } else { layout.running };
            ops.push(Op::Dot3 {
                dst: layout.dot,
                a: layout.dir,
                b: cand,
            });
            ops.push(super::cmp_op(cmp, layout.cond, layout.dot, prev));
            if k + 1 < count {
                ops.push(Op::Select {
                    dst: layout.running,
                    cond: layout.cond,
                    t: layout.dot,
                    f: prev,
                });
            }
            let prior = if k == 0 { layout.initial } else { layout.dst };
            ops.push(Op::VecSelect {
                count: 3,
                dst: layout.dst,
                cond: layout.cond,
                t: cand,
                f: prior,
            });
        }
        ops
    }

    fn reduction_prologue(layout: &ReductionLayout, count: u16) -> Vec<Op> {
        let mut regs = Vec::new();
        regs.extend(layout.dir..layout.dir + 3);
        regs.extend(layout.cand..layout.cand + 3 * count);
        if layout.initial == layout.dst {
            regs.extend(layout.dst..layout.dst + 3);
        } else {
            regs.extend(layout.initial..layout.initial + 3);
        }
        regs.push(layout.score);
        regs.into_iter()
            .map(|dst| Op::LoadInput { dst, slot: dst })
            .collect()
    }

    fn reduction_inputs(num_regs: u16, score: u16) -> Vec<Lane16> {
        (0..num_regs)
            .map(|r| {
                lanes(move |i| {
                    if r == score {
                        0.0
                    } else {
                        ((i as i32 * 7 + r as i32 * 13) % 19) as f32 * 0.25 - 2.0
                    }
                })
            })
            .collect()
    }

    fn reduction_raw(layout: &ReductionLayout, count: u16, cmp: CmpOp) -> RawShader {
        let mut body = reduction_prologue(layout, count);
        body.extend(reduction_chain(layout, count, cmp));
        body.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: layout.dst + c,
        }));
        frag(body, layout.num_regs, Vec::new(), Vec::new())
    }

    #[test]
    fn fuses_argmax_dot_chain_into_arg_dot3() {
        let layout = reduction_layout(3, true);
        let inputs = reduction_inputs(layout.num_regs, layout.score);
        let optimized = differential(
            reduction_raw(&layout, 3, CmpOp::Gt),
            &[],
            &inputs,
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    count: 3,
                    cmp: CmpOp::Gt,
                    ..
                }
            )),
            "{:?}",
            optimized.ops
        );
        assert!(!optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
    }

    #[test]
    fn fuses_argmax_dot_chain_with_separate_initial_vector() {
        let layout = reduction_layout(3, false);
        let inputs = reduction_inputs(layout.num_regs, layout.score);
        let optimized = differential(
            reduction_raw(&layout, 3, CmpOp::Gt),
            &[],
            &inputs,
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    count: 3,
                    cmp: CmpOp::Gt,
                    ..
                }
            )),
            "{:?}",
            optimized.ops
        );
        let arg_dst = optimized
            .ops
            .iter()
            .find_map(|op| match *op {
                Op::ArgDot3 { dst, .. } => Some(dst),
                _ => None,
            })
            .expect("the chain fuses into an ArgDot3");
        // The seed copy now coalesces onto its dead source, so the `ArgDot3` destination is the
        // prologue's input-loaded initial vector; a surviving `VecMov` seed is equally valid.
        let seed_from_input = optimized.ops.iter().any(|op| match *op {
            Op::LoadInput { dst, .. } | Op::VecLoadInput { dst, .. } => dst == arg_dst,
            _ => false,
        });
        assert!(
            seed_from_input
                || optimized
                    .ops
                    .iter()
                    .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "{:?}",
            optimized.ops
        );
        assert!(!optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
    }

    #[test]
    fn fuses_argmin_dot_chain_with_lt() {
        let layout = reduction_layout(3, true);
        let inputs = reduction_inputs(layout.num_regs, layout.score);
        let optimized = differential(
            reduction_raw(&layout, 3, CmpOp::Lt),
            &[],
            &inputs,
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    count: 3,
                    cmp: CmpOp::Lt,
                    ..
                }
            )),
            "{:?}",
            optimized.ops
        );
        assert!(!optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
    }

    #[test]
    fn fuses_a_longer_argmax_dot_chain() {
        let layout = reduction_layout(4, false);
        let inputs = reduction_inputs(layout.num_regs, layout.score);
        let optimized = differential(
            reduction_raw(&layout, 4, CmpOp::Gt),
            &[],
            &inputs,
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::ArgDot3 { count: 4, .. })),
            "{:?}",
            optimized.ops
        );
    }

    fn fused(ops: Vec<Op>, num_regs: u16) -> Vec<Op> {
        let mut ops = ops;
        super::reduction::fuse(&mut ops, num_regs as usize);
        ops
    }

    #[test]
    fn reduction_refuses_when_the_running_score_is_read_after_the_chain() {
        let layout = reduction_layout(3, true);
        let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
        ops.push(Op::StoreOutput {
            slot: 3,
            src: layout.running,
        });
        let out = fused(ops, layout.num_regs);
        assert!(
            !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn reduction_refuses_when_the_direction_overlaps_the_output() {
        let layout = reduction_layout(3, true);
        let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
        for op in &mut ops {
            if let Op::Dot3 { a, .. } = op {
                *a = layout.dst;
            }
        }
        let out = fused(ops, layout.num_regs);
        assert!(
            !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn reduction_refuses_a_jump_into_the_middle_of_the_chain() {
        let layout = reduction_layout(3, true);
        let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
        ops.push(Op::Jump { target: 1 });
        let out = fused(ops, layout.num_regs);
        assert!(
            !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
            "{out:?}"
        );
    }

    fn compiled(ops: Vec<Op>, num_regs: u16, consts: Vec<(u16, f32)>) -> CompiledShader {
        CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops,
            num_regs: num_regs as usize,
            const_inits: consts,
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        }
    }

    fn constant_mov_body() -> Vec<Op> {
        let mut ops = vec![
            Op::Mov { dst: 0, src: 3 },
            Op::Mov { dst: 1, src: 5 },
            Op::Mov { dst: 2, src: 7 },
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 0,
                s: 8,
            },
        ];
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 10 + c,
        }));
        ops
    }

    fn constant_movs() -> Vec<(u16, f32)> {
        vec![(3, 1.5), (5, -2.0), (7, 0.25), (8, 2.0)]
    }

    #[test]
    fn op_stays_within_the_twelve_byte_budget() {
        assert_eq!(core::mem::size_of::<Op>(), 12);
    }

    #[test]
    fn fuses_a_compiled_directional_search() {
        let fs = r#"
            precision mediump float;
            varying vec3 v_dir;
            varying vec3 v_c0;
            varying vec3 v_c1;
            varying vec3 v_c2;
            void main() {
                vec3 bestv = v_c0;
                float best = -1e9;
                float d0 = dot(v_dir, v_c0);
                if (d0 > best) { best = d0; bestv = v_c0; }
                float d1 = dot(v_dir, v_c1);
                if (d1 > best) { best = d1; bestv = v_c1; }
                float d2 = dot(v_dir, v_c2);
                if (d2 > best) { best = d2; bestv = v_c2; }
                gl_FragColor = vec4(bestv, 1.0);
            }
        "#;
        let raw = crate::shader::glsl::compile_stage(
            fs,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("compiles");
        let inputs: Vec<Lane16> = (0..16)
            .map(|s: i32| lanes(move |i| ((i as i32 * 5 + s * 11) % 13) as f32 * 0.2 - 1.2))
            .collect();
        let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::ArgDot3 { count: 3, .. })),
            "{:?}",
            optimized.ops
        );
    }

    #[test]
    fn packs_constant_movs_into_one_vec_mov() {
        let before = compiled(constant_mov_body(), 13, constant_movs());
        let mut after = before.clone();
        super::reduction::pack_const_movs(&mut after);
        assert!(
            after
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "{:?}",
            after.ops
        );
        assert!(
            !after.ops.iter().any(|op| matches!(op, Op::Mov { .. })),
            "{:?}",
            after.ops
        );

        let (plain, alive_plain) = run_fragment(&before, &[], &[], Lane16::all_ones());
        let (packed, alive_packed) = run_fragment(&after, &[], &[], Lane16::all_ones());
        assert_eq!(bits(alive_plain), bits(alive_packed));
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                assert_eq!(
                    bits(plain[slot][c]),
                    bits(packed[slot][c]),
                    "slot {slot} channel {c}"
                );
            }
        }
    }

    #[test]
    fn pack_const_movs_refuses_a_non_constant_source() {
        let mut ops = constant_mov_body();
        ops[1] = Op::Mov { dst: 1, src: 9 };
        let mut shader = compiled(ops, 13, constant_movs());
        super::reduction::pack_const_movs(&mut shader);
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            shader.ops
        );
    }

    /// Runs two hand-built shaders through the VM and requires bit-identical output.
    fn same_vm_output(a: &CompiledShader, b: &CompiledShader, inputs: &[Lane16]) {
        let (oa, aa) = run_fragment(a, &[], inputs, Lane16::all_ones());
        let (ob, ab) = run_fragment(b, &[], inputs, Lane16::all_ones());
        assert_eq!(bits(aa), bits(ab), "surviving lanes differ");
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4usize {
                assert_eq!(
                    bits(oa[slot][c]),
                    bits(ob[slot][c]),
                    "slot {slot} channel {c}"
                );
            }
        }
    }

    fn reduce_inputs(n: u16) -> Vec<Lane16> {
        (0..n as i32)
            .map(|r| lanes(move |i| ((i as i32 * 5 + r * 11) % 17) as f32 * 0.25 - 2.0))
            .collect()
    }

    fn combine(is_min: bool, dst: u16, a: u16, b: u16) -> Op {
        if is_min {
            Op::Min { dst, a, b }
        } else {
            Op::Max { dst, a, b }
        }
    }

    /// `max`/`min` over `count` dot products of one direction and contiguous candidates, either
    /// as an interleaved left fold or as a balanced tree. Returns `(ops, result, intermediates)`.
    fn reduce_ops(count: u16, is_min: bool, tree: bool) -> (Vec<Op>, u16, Vec<u16>) {
        let (dir, base) = (0u16, 3u16);
        let mut ops: Vec<Op> = (0..(3 + 3 * count))
            .map(|r| Op::LoadInput { dst: r, slot: r })
            .collect();
        let mut next = base + 3 * count;
        let mut intermediates = Vec::new();
        let mut level = Vec::new();
        for k in 0..count {
            ops.push(Op::Dot3 {
                dst: next,
                a: dir,
                b: base + 3 * k,
            });
            level.push(next);
            intermediates.push(next);
            next += 1;
        }
        if tree {
            while level.len() > 1 {
                let mut up = Vec::new();
                let mut i = 0;
                while i < level.len() {
                    if i + 1 < level.len() {
                        ops.push(combine(is_min, next, level[i], level[i + 1]));
                        up.push(next);
                        intermediates.push(next);
                        next += 1;
                        i += 2;
                    } else {
                        up.push(level[i]);
                        i += 1;
                    }
                }
                level = up;
            }
        } else {
            let mut acc = level[0];
            for (k, &dot) in level.iter().enumerate().skip(1) {
                let _ = k;
                ops.push(combine(is_min, next, acc, dot));
                intermediates.push(next);
                acc = next;
                next += 1;
            }
            level = vec![acc];
        }
        (ops, level[0], intermediates)
    }

    #[test]
    fn fuses_linear_and_tree_dot_reductions() {
        let cases = [
            (2u16, false, false),
            (3, false, false),
            (4, false, true),
            (3, true, false),
            (4, true, true),
        ];
        for (count, is_min, tree) in cases {
            let (mut ops, dst, _) = reduce_ops(count, is_min, tree);
            ops.push(Op::StoreOutput { slot: 0, src: dst });
            let before = compiled(ops, 40, Vec::new());
            let mut after = before.clone();
            super::reduction::fuse(&mut after.ops, after.num_regs);
            let fused = after.ops.iter().find_map(|op| match *op {
                Op::ReduceDot3 {
                    count: c,
                    is_min: m,
                    dst: d,
                    ..
                } => Some((c, m, d)),
                _ => None,
            });
            assert_eq!(fused, Some((count as u8, is_min, dst)), "{:?}", after.ops);
            assert!(!after
                .ops
                .iter()
                .any(|op| matches!(op, Op::Dot3 { .. } | Op::Max { .. } | Op::Min { .. })));
            let inputs = reduce_inputs(3 + 3 * count);
            same_vm_output(&before, &after, &inputs);
        }
    }

    #[test]
    fn dot_reduction_refuses_a_live_intermediate() {
        let (mut ops, dst, intermediates) = reduce_ops(3, false, false);
        ops.push(Op::StoreOutput { slot: 0, src: dst });
        ops.push(Op::StoreOutput {
            slot: 1,
            src: intermediates[0],
        });
        let mut shader = compiled(ops, 40, Vec::new());
        super::reduction::fuse(&mut shader.ops, shader.num_regs);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::ReduceDot3 { .. })),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn dot_reduction_refuses_a_jump_into_the_chain() {
        let (mut ops, dst, _) = reduce_ops(3, false, false);
        ops.push(Op::StoreOutput { slot: 0, src: dst });
        let inside = ops
            .iter()
            .position(|op| matches!(op, Op::Dot3 { .. }))
            .expect("the chain has a Dot3") as u32
            + 1;
        ops.push(Op::Jump { target: inside });
        let mut shader = compiled(ops, 40, Vec::new());
        super::reduction::fuse(&mut shader.ops, shader.num_regs);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::ReduceDot3 { .. })),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn dot_reduction_refuses_when_the_direction_overlaps_the_output() {
        let (mut ops, dst, _) = reduce_ops(3, false, false);
        for op in &mut ops {
            if let Op::Dot3 { a, .. } = op {
                *a = dst;
            }
        }
        ops.push(Op::StoreOutput { slot: 0, src: dst });
        let mut shader = compiled(ops, 40, Vec::new());
        super::reduction::fuse(&mut shader.ops, shader.num_regs);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::ReduceDot3 { .. })),
            "{:?}",
            shader.ops
        );
    }

    fn masked_clear_body(skip: u32, src: u16) -> Vec<Op> {
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Gt { dst: 1, a: 0, b: 2 },
            Op::MaskPush { cond: 1, skip },
            Op::MaskedMov { dst: 3, src },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 3 },
        ]
    }

    #[test]
    fn fuses_masked_clear_into_one_op() {
        let before = compiled(
            masked_clear_body(4, 4),
            8,
            vec![(2, 0.0), (4, 0.0), (3, 0.5)],
        );
        let mut after = before.clone();
        super::reduction::fuse_masked_clears(&mut after);
        assert!(
            after
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedClearIf { dst: 3, cond: 1 })),
            "{:?}",
            after.ops
        );
        assert_eq!(after.ops.len(), before.ops.len() - 2, "{:?}", after.ops);
        let inputs = vec![lanes(|i| i as f32 - 7.5)];
        same_vm_output(&before, &after, &inputs);
    }

    #[test]
    fn masked_clear_refuses_a_non_zero_source() {
        let mut shader = compiled(
            masked_clear_body(4, 4),
            8,
            vec![(2, 0.0), (4, 1.0), (3, 0.5)],
        );
        super::reduction::fuse_masked_clears(&mut shader);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedClearIf { .. })),
            "{:?}",
            shader.ops
        );
    }

    #[test]
    fn masked_clear_refuses_a_jump_into_the_window() {
        let mut ops = masked_clear_body(4, 4);
        ops.push(Op::Jump { target: 4 });
        let mut shader = compiled(ops, 8, vec![(2, 0.0), (4, 0.0), (3, 0.5)]);
        super::reduction::fuse_masked_clears(&mut shader);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedClearIf { .. })),
            "{:?}",
            shader.ops
        );

        let mut ops = masked_clear_body(5, 4);
        ops.push(Op::Jump { target: 0 });
        let mut shader = compiled(ops, 8, vec![(2, 0.0), (4, 0.0), (3, 0.5)]);
        super::reduction::fuse_masked_clears(&mut shader);
        assert!(
            !shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedClearIf { .. })),
            "{:?}",
            shader.ops
        );
    }

    fn seed_consts(seed: [f32; 3], dir: Option<[f32; 3]>, score: Option<f32>) -> Vec<(u16, f32)> {
        let mut consts = vec![
            (3, 0.0),
            (4, 1.0),
            (5, 0.0),
            (6, 0.0),
            (7, 0.0),
            (8, 1.0),
            (9, 0.0),
            (10, 0.0),
            (11, 1.0),
            (30, seed[0]),
            (31, seed[1]),
            (32, seed[2]),
        ];
        if let Some(dir) = dir {
            consts.extend([(0, dir[0]), (1, dir[1]), (2, dir[2])]);
        }
        if let Some(score) = score {
            consts.push((20, score));
        }
        consts
    }

    fn seed_ops(load_dir: bool, score: u16) -> Vec<Op> {
        let mut ops = Vec::new();
        if load_dir {
            ops.extend((0..3u16).map(|r| Op::LoadInput { dst: r, slot: r }));
        }
        ops.push(Op::VecMov {
            count: 3,
            dst: 40,
            src: 30,
        });
        ops.push(Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score,
            count: 2,
            cmp: CmpOp::Gt,
        });
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        ops
    }

    #[test]
    fn self_seeds_arg_dot3_from_a_preceding_dot3() {
        let mut ops = seed_ops(true, 20);
        ops.insert(
            3,
            Op::Dot3 {
                dst: 20,
                a: 0,
                b: 30,
            },
        );
        let before = compiled(ops, 48, seed_consts([1.0, 0.0, 0.0], None, None));
        let mut after = before.clone();
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    count: 3,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        assert!(
            !after.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            after.ops
        );
        let inputs: Vec<Lane16> = (0..3)
            .map(|r: i32| lanes(move |i| ((i as i32 * 3 + r * 7) % 11) as f32 * 0.2 - 1.0))
            .collect();
        same_vm_output(&before, &after, &inputs);
    }

    #[test]
    fn self_seeds_arg_dot3_from_a_constant_direction() {
        // dir = (0, 1, 0) and seed = (1, 0, 0) give dot == 0.0, so no `Dot3` is needed.
        let before = compiled(
            seed_ops(false, 20),
            48,
            seed_consts([1.0, 0.0, 0.0], Some([0.0, 1.0, 0.0]), Some(0.0)),
        );
        let mut after = before.clone();
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    count: 3,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        same_vm_output(&before, &after, &[]);
    }

    #[test]
    fn self_seed_refuses_a_mismatched_score() {
        let before = compiled(
            seed_ops(false, 20),
            48,
            seed_consts([1.0, 0.0, 0.0], Some([0.0, 1.0, 0.0]), Some(5.0)),
        );
        let mut after = before.clone();
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            !after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        assert!(
            after
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "{:?}",
            after.ops
        );
    }

    #[test]
    fn self_seeds_arg_dot3_from_a_unit_axis_seed() {
        // `best = vec3(0, 1, 0); bestDot = dot(dir, best)` folds to `dir.y`, so `score == dir + 1`.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::VecMov {
                count: 3,
                dst: 40,
                src: 30,
            },
            Op::ArgDot3 {
                dst: 40,
                dir: 0,
                base: 3,
                score: 1,
                count: 3,
                cmp: CmpOp::Gt,
            },
        ];
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        let before = compiled(ops, 48, seed_consts([0.0, 1.0, 0.0], None, None));
        let mut after = before.clone();
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    count: 4,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        assert!(
            !after.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            after.ops
        );
        let inputs: Vec<Lane16> = (0..3)
            .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
            .collect();
        same_vm_output(&before, &after, &inputs);
    }

    #[test]
    fn self_seed_refuses_a_non_unit_axis_seed() {
        // `vec3(0, 2, 0)` does not fold to a single direction component.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::VecMov {
                count: 3,
                dst: 40,
                src: 30,
            },
            Op::ArgDot3 {
                dst: 40,
                dir: 0,
                base: 3,
                score: 1,
                count: 3,
                cmp: CmpOp::Gt,
            },
        ];
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        let mut after = compiled(ops, 48, seed_consts([0.0, 2.0, 0.0], None, None));
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            !after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        assert!(
            after
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "{:?}",
            after.ops
        );
    }

    #[test]
    fn self_seed_refuses_a_unit_axis_with_the_wrong_score_register() {
        // `init = (0, 1, 0)` but `score` is `dir.x`, not `dir.y`.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::VecMov {
                count: 3,
                dst: 40,
                src: 30,
            },
            Op::ArgDot3 {
                dst: 40,
                dir: 0,
                base: 3,
                score: 0,
                count: 3,
                cmp: CmpOp::Gt,
            },
        ];
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        let mut after = compiled(ops, 48, seed_consts([0.0, 1.0, 0.0], None, None));
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            !after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
    }

    #[test]
    fn compiled_loop_seed_copies_are_adjacent_to_arg_dot3() {
        // The raymarch loop shape from `vgpu/raymarched-fractal`: a six-way directional search
        // inside an outer loop. `fuse` leaves a dead `Mov { dst: bestDot, src: p.y }` between each
        // seed `VecMov` and its `ArgDot3`; `eliminate_dead_ops` must drop it before `self_seed`.
        let fs = r#"
            precision mediump float;
            uniform vec3 u_ro;
            uniform vec3 u_rd;
            uniform vec3 u_v1;
            uniform vec3 u_v2;
            uniform vec3 u_v3;
            varying vec2 v_uv;
            void main() {
                vec3 ro = u_ro;
                vec3 rd = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
                float t = 0.0;
                float acc = 0.0;
                vec3 p = ro;
                for (int i = 0; i < 64; i++) {
                    p = ro + rd * t;
                    for (int k = 0; k < 6; k++) {
                        vec3 best = vec3(0.0, 1.0, 0.0);
                        float bestDot = dot(p, best);
                        float d1 = dot(p, u_v1); if (d1 > bestDot) { bestDot = d1; best = u_v1; }
                        float d2 = dot(p, u_v2); if (d2 > bestDot) { bestDot = d2; best = u_v2; }
                        float d3 = dot(p, u_v3); if (d3 > bestDot) { bestDot = d3; best = u_v3; }
                        p = p * 2.0 - best;
                    }
                    float d = length(p) - 1.0;
                    if (d < 0.001) break;
                    t += d;
                    acc += d;
                }
                gl_FragColor = vec4(acc, p.x, p.y, 1.0);
            }
        "#;
        let mut raw = crate::shader::glsl::compile_stage(
            fs,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("compiles");
        // `vgpu/raymarched-fractal` hard-codes its candidate directions. Give this compiled shader
        // the same immutable-constant candidates so the `ArgDot3` base block is known at opt time.
        let offset = |name: &str| {
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .map(|u| u.offset)
        };
        let candidates = [
            (offset("u_v1"), [0.6f32, 0.8, 0.0]),
            (offset("u_v2"), [0.0, 0.6, 0.8]),
            (offset("u_v3"), [0.8, 0.0, 0.6]),
        ];
        let const_value = |off: u16| -> Option<f32> {
            candidates.iter().find_map(|&(start, v)| {
                start
                    .filter(|&s| off >= s && off < s + 3)
                    .map(|s| v[(off - s) as usize])
            })
        };
        let moved: Vec<(u16, f32)> = raw
            .uniform_inits
            .iter()
            .filter_map(|&(r, off)| const_value(off).map(|v| (r, v)))
            .collect();
        raw.uniform_inits
            .retain(|&(_, off)| const_value(off).is_none());
        raw.const_inits.extend(moved);
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        let args = optimized
            .ops
            .iter()
            .filter(|op| matches!(op, Op::ArgDot3 { .. }))
            .count();
        assert_eq!(
            args, 6,
            "the six loop sites must fuse to ArgDot3: {:?}",
            optimized.ops
        );
        let seeded = optimized
            .ops
            .iter()
            .filter(|op| {
                matches!(
                    op,
                    Op::ArgDot3 {
                        score: u16::MAX,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            seeded, 6,
            "all six loop sites must self-seed: {:?}",
            optimized.ops
        );
        let seed_copy_left = optimized.ops.iter().enumerate().any(|(i, op)| {
            matches!(op, Op::VecMov { count: 3, .. })
                && matches!(optimized.ops.get(i + 1), Some(Op::ArgDot3 { .. }))
        });
        assert!(
            !seed_copy_left,
            "no per-site seed copy may remain before an ArgDot3: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn self_seed_reaches_all_loop_sites_behind_dead_seed_copies() {
        // Six loop sites shaped like `vgpu/raymarched-fractal`: each copies `vec3(0,1,0)` into the
        // accumulator, leaves a dead `Mov { dst, src: score }` between the copy and its `ArgDot3`,
        // and self-seeds only after `eliminate_dead_ops` removes that dead copy.
        let mut ops = vec![
            Op::LoadInput { dst: 10, slot: 0 },
            Op::LoadInput { dst: 11, slot: 1 },
            Op::LoadInput { dst: 12, slot: 2 },
            Op::Mov { dst: 20, src: 25 },
            Op::LoopLt {
                a: 20,
                b: 26,
                exit: 0,
            },
        ];
        for c in 0..4u16 {
            ops.push(Op::Mov {
                dst: 30 + c,
                src: 25,
            });
        }
        let loop_start = 4usize;
        for site in 0..6u16 {
            let dst = 100 + 4 * site;
            ops.push(Op::VecMov {
                count: 3,
                dst,
                src: 50,
            });
            ops.push(Op::Mov {
                dst: 70 + site,
                src: 11,
            });
            ops.push(Op::ArgDot3 {
                dst,
                dir: 10,
                base: 60,
                score: 11,
                count: 3,
                cmp: CmpOp::Gt,
            });
            for c in 0..3u16 {
                ops.push(Op::Add {
                    dst: 30 + c,
                    a: 30 + c,
                    b: dst + c,
                });
            }
        }
        ops.push(Op::MaskedAdd {
            dst: 20,
            a: 20,
            b: 27,
        });
        let loop_end = ops.len();
        ops.push(Op::LoopEnd {
            target: loop_start as u32,
        });
        if let Op::LoopLt { exit, .. } = &mut ops[loop_start] {
            *exit = (loop_end + 1) as u32;
        }
        ops.extend(stores(30));
        let consts = vec![
            (25, 0.0),
            (26, 6.0),
            (27, 1.0),
            (50, 0.0),
            (51, 1.0),
            (52, 0.0),
            (60, 0.6),
            (61, 0.8),
            (62, 0.0),
            (63, 0.0),
            (64, 0.6),
            (65, 0.8),
            (66, 0.8),
            (67, 0.0),
            (68, 0.6),
        ];
        let before = compiled(ops, 140, consts);
        let inputs: Vec<Lane16> = (0..3)
            .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
            .collect();
        // Negative control: without the dead-op pass the copy still separates the pair.
        let mut blind = before.clone();
        super::reduction::self_seed_arg_dot3(&mut blind);
        assert_eq!(
            blind
                .ops
                .iter()
                .filter(|op| matches!(
                    op,
                    Op::ArgDot3 {
                        score: u16::MAX,
                        ..
                    }
                ))
                .count(),
            0,
            "the dead copy must block self-seeding: {:?}",
            blind.ops
        );
        // The fixed pipeline order drops the dead copies first, so every site self-seeds.
        let mut fixed = before.clone();
        fixed.ops = super::eliminate_dead_ops(
            std::mem::take(&mut fixed.ops),
            fixed.num_regs,
            &mut super::RegRefs::default(),
        );
        super::reduction::self_seed_arg_dot3(&mut fixed);
        assert_eq!(
            fixed
                .ops
                .iter()
                .filter(|op| matches!(
                    op,
                    Op::ArgDot3 {
                        score: u16::MAX,
                        ..
                    }
                ))
                .count(),
            6,
            "all six loop sites must self-seed: {:?}",
            fixed.ops
        );
        assert!(
            !fixed
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
            "the per-site seed copies must be gone: {:?}",
            fixed.ops
        );
        same_vm_output(&before, &fixed, &inputs);
    }

    /// One `VecMov{init}; ArgDot3{score: dir + 1}` site writing `dst..dst + 3`.
    fn unit_axis_site(dst: u16) -> Vec<Op> {
        vec![
            Op::VecMov {
                count: 3,
                dst,
                src: 30,
            },
            Op::ArgDot3 {
                dst,
                dir: 0,
                base: 3,
                score: 1,
                count: 3,
                cmp: CmpOp::Gt,
            },
        ]
    }

    #[test]
    fn self_seed_dedupes_identical_constant_blocks() {
        // Ten identical `[init, candidates..]` sites must share one 12-register packed block.
        let mut ops: Vec<Op> = (0..3u16)
            .map(|r| Op::LoadInput { dst: r, slot: r })
            .collect();
        for site in 0..10u16 {
            let dst = 40 + 4 * site;
            ops.extend(unit_axis_site(dst));
            ops.extend((0..3u16).map(|c| Op::StoreOutput {
                slot: c,
                src: dst + c,
            }));
        }
        let before = compiled(ops, 80, seed_consts([0.0, 1.0, 0.0], None, None));
        let mut after = before.clone();
        super::reduction::self_seed_arg_dot3(&mut after);
        let seeded = after
            .ops
            .iter()
            .filter(|op| {
                matches!(
                    op,
                    Op::ArgDot3 {
                        score: u16::MAX,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(seeded, 10, "{:?}", after.ops);
        assert_eq!(
            after.const_inits.len() - before.const_inits.len(),
            12,
            "one shared (count + 1) * 3 block, not one per site"
        );
        assert_eq!(
            after.num_regs,
            before.num_regs + 12,
            "num_regs must stay small"
        );
        let inputs: Vec<Lane16> = (0..3)
            .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
            .collect();
        same_vm_output(&before, &after, &inputs);
    }

    #[test]
    fn self_seeds_a_loop_site_whose_constants_are_rematerialised() {
        // Inside a loop the compiler re-materialises `vec3(0, 1, 0)` into fresh registers from the
        // hoisted block, so `init` is written in `ops`; the block still holds one constant value.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
        ];
        ops.push(Op::Mov { dst: 2, src: 12 });
        ops.push(Op::LoopLt {
            a: 1,
            b: 5,
            exit: 12,
        });
        ops.push(Op::Mov { dst: 50, src: 30 });
        ops.push(Op::Mov { dst: 51, src: 31 });
        ops.push(Op::Mov { dst: 52, src: 32 });
        ops.push(Op::VecMov {
            count: 3,
            dst: 40,
            src: 50,
        });
        ops.push(Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: 1,
            count: 3,
            cmp: CmpOp::Gt,
        });
        ops.push(Op::MaskedAdd {
            dst: 1,
            a: 1,
            b: 12,
        });
        ops.push(Op::LoopEnd { target: 3 });
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        let mut consts = seed_consts([0.0, 1.0, 0.0], None, None);
        // The loop-local copy is also declared at draw time with the same bits.
        consts.extend([(50, 0.0), (51, 1.0), (52, 0.0)]);
        let mut after = compiled(ops, 80, consts);
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    count: 4,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
        assert!(
            !after.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            after.ops
        );
    }

    #[test]
    fn self_seed_refuses_a_loop_site_rematerialised_from_a_different_value() {
        // The loop overwrites `init` with a *different* constant, so it is not stable.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
        ];
        ops.push(Op::Mov { dst: 2, src: 12 });
        ops.push(Op::LoopLt {
            a: 1,
            b: 5,
            exit: 12,
        });
        ops.push(Op::Mov { dst: 50, src: 33 });
        ops.push(Op::Mov { dst: 51, src: 34 });
        ops.push(Op::Mov { dst: 52, src: 35 });
        ops.push(Op::VecMov {
            count: 3,
            dst: 40,
            src: 50,
        });
        ops.push(Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: 1,
            count: 3,
            cmp: CmpOp::Gt,
        });
        ops.push(Op::MaskedAdd {
            dst: 1,
            a: 1,
            b: 12,
        });
        ops.push(Op::LoopEnd { target: 3 });
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 40 + c,
        }));
        let mut consts = seed_consts([0.0, 1.0, 0.0], None, None);
        consts.extend([
            (33, 1.0),
            (34, 0.0),
            (35, 0.0),
            (50, 0.0),
            (51, 1.0),
            (52, 0.0),
        ]);
        let mut after = compiled(ops, 80, consts);
        super::reduction::self_seed_arg_dot3(&mut after);
        assert!(
            !after.ops.iter().any(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            )),
            "{:?}",
            after.ops
        );
    }

    #[test]
    fn fuses_a_compiled_max_of_dots() {
        let fs = r#"
            precision mediump float;
            varying vec3 v_dir;
            varying vec3 v_c0;
            varying vec3 v_c1;
            varying vec3 v_c2;
            varying vec3 v_c3;
            void main() {
                float m = max(max(dot(v_dir, v_c0), dot(v_dir, v_c1)),
                              max(dot(v_dir, v_c2), dot(v_dir, v_c3)));
                gl_FragColor = vec4(m, 0.0, 0.0, 1.0);
            }
        "#;
        let raw = crate::shader::glsl::compile_stage(
            fs,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl1,
        )
        .expect("compiles");
        let inputs: Vec<Lane16> = (0..16)
            .map(|s: i32| lanes(move |i| ((i as i32 * 5 + s * 11) % 13) as f32 * 0.2 - 1.2))
            .collect();
        let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::ReduceDot3 { count: 4, .. })),
            "{:?}",
            optimized.ops
        );
    }

    #[test]
    fn pack_const_movs_refuses_a_jump_into_the_run() {
        let mut ops = constant_mov_body();
        ops.push(Op::Jump { target: 1 });
        let mut shader = compiled(ops, 13, constant_movs());
        super::reduction::pack_const_movs(&mut shader);
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
            "{:?}",
            shader.ops
        );
    }

    /// Compiles one fragment stage and returns it raw plus optimized, so a test can count ops on
    /// both sides and still run the VM.
    fn compile_frag(src: &str) -> (RawShader, CompiledShader) {
        let api = crate::shader::ir::GlApi::WebGl1;
        let raw =
            crate::shader::glsl::compile_stage(src, ShaderStage::Fragment, api).expect("compiles");
        let optimized = optimize_and_verify(raw.clone()).expect("optimizer accepts the shader");
        (raw, optimized)
    }

    fn pow_frag(exp: f32) -> String {
        format!(
            "precision highp float;
             void main() {{
                 float x = gl_FragCoord.x * 0.03125;
                 gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0);
             }}"
        )
    }

    #[test]
    fn reduce_const_pow_positive_half_integer_matches_vm() {
        let inputs = vec![lanes(|i| i as f32 / 16.0)];
        for exp in [1.5f32, 2.5, 0.25] {
            let source = format!(
                "precision highp float; varying float x; void main() {{ \
                 gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
            );
            let (raw, shader) = compile_frag(&source);
            assert!(raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })));
            assert!(!shader
                .ops
                .iter()
                .chain(&shader.setup_ops)
                .any(|op| matches!(op, Op::Pow { .. })));
            let (original, _) = run_fragment(&raw.unoptimized(), &[], &inputs, Lane16::all_ones());
            let (optimized, _) = run_fragment(&shader, &[], &inputs, Lane16::all_ones());
            for (a, b) in original[0][0]
                .to_array()
                .into_iter()
                .zip(optimized[0][0].to_array())
            {
                assert!((a - b).abs() < 1e-4, "pow({exp}): {a} vs {b}");
            }
            let uniform_source = format!(
                "precision highp float; uniform float x; void main() {{ \
                 gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
            );
            let (uniform_raw, uniform_shader) = compile_frag(&uniform_source);
            assert!(!uniform_shader
                .ops
                .iter()
                .chain(&uniform_shader.setup_ops)
                .any(|op| matches!(op, Op::Pow { .. })));
            for x in [0.0, 0.3] {
                let (a, _) = run_fragment(
                    &uniform_raw.clone().unoptimized(),
                    &[x],
                    &[],
                    Lane16::all_ones(),
                );
                let (b, _) = run_fragment(&uniform_shader, &[x], &[], Lane16::all_ones());
                assert!((a[0][0].to_array()[0] - b[0][0].to_array()[0]).abs() < 1e-4);
            }
        }
        for exp in [-1.25f32, -0.25] {
            let (_, shader) = compile_frag(&pow_frag(exp));
            assert!(shader
                .ops
                .iter()
                .chain(&shader.setup_ops)
                .any(|op| matches!(op, Op::Pow { .. })));
        }
    }

    #[test]
    fn licm_hoists_pure_chain_out_of_nested_loops() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mov { dst: 1, src: 7 },
                Op::Mov { dst: 6, src: 7 },
                Op::LoopLt {
                    a: 1,
                    b: 8,
                    exit: 14,
                },
                Op::Add { dst: 2, a: 0, b: 9 },
                Op::Mul { dst: 3, a: 2, b: 9 },
                Op::Mov { dst: 4, src: 7 },
                Op::LoopLt {
                    a: 4,
                    b: 8,
                    exit: 12,
                },
                Op::Mul { dst: 5, a: 3, b: 9 },
                Op::MaskedAdd { dst: 6, a: 6, b: 5 },
                Op::MaskedAdd { dst: 4, a: 4, b: 9 },
                Op::LoopEnd { target: 7 },
                Op::MaskedAdd { dst: 1, a: 1, b: 9 },
                Op::LoopEnd { target: 3 },
                Op::StoreOutput { slot: 0, src: 6 },
            ],
            10,
            vec![(7, 0.0), (8, 2.0), (9, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32 * 0.25)];
        let original = raw.clone().unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        super::verify(&optimized).expect("valid hoisted control flow");
        let first_loop = optimized
            .ops
            .iter()
            .position(|op| matches!(op, Op::LoopLt { .. }))
            .expect("loop");
        for dst in [2, 3, 5] {
            assert!(optimized.ops[..first_loop]
                .iter()
                .any(|op| super::op_writes_reg(op, dst)));
        }
        let (a, alive_a) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, alive_b) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(alive_a), bits(alive_b));
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
        differential(raw, &[], &inputs, Lane16::all_ones(), None);
    }

    #[test]
    fn licm_does_not_hoist_zero_trip_live_out() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mov { dst: 1, src: 4 },
                Op::Mov { dst: 2, src: 0 },
                Op::LoopLt {
                    a: 1,
                    b: 4,
                    exit: 7,
                },
                Op::Add { dst: 2, a: 0, b: 5 },
                Op::MaskedAdd { dst: 1, a: 1, b: 5 },
                Op::LoopEnd { target: 3 },
                Op::StoreOutput { slot: 0, src: 2 },
            ],
            6,
            vec![(4, 0.0), (5, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32)];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(matches!(optimized.ops[4], Op::Add { dst: 2, .. }));
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
        assert_eq!(bits(b[0][0]), bits(inputs[0]));
    }

    #[test]
    fn licm_preserves_divergent_loop_lanes() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::LoadInput { dst: 7, slot: 1 },
                Op::Mov { dst: 1, src: 8 },
                Op::Mov { dst: 3, src: 8 },
                Op::LoopLt {
                    a: 1,
                    b: 7,
                    exit: 9,
                },
                Op::Add { dst: 2, a: 0, b: 9 },
                Op::MaskedAdd { dst: 3, a: 3, b: 2 },
                Op::MaskedAdd { dst: 1, a: 1, b: 9 },
                Op::LoopEnd { target: 4 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            10,
            vec![(8, 0.0), (9, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32 * 0.25), lanes(|i| (i % 3) as f32)];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(matches!(optimized.ops[4], Op::Add { dst: 2, .. }));
        for active in [
            Lane16::all_ones(),
            lanes(|i| {
                if i % 2 == 0 {
                    f32::from_bits(u32::MAX)
                } else {
                    0.0
                }
            }),
        ] {
            let (a, alive_a) = run_fragment(&original, &[], &inputs, active);
            let (b, alive_b) = run_fragment(&optimized, &[], &inputs, active);
            assert_eq!(bits(alive_a), bits(alive_b));
            assert_eq!(bits(a[0][0]), bits(b[0][0]));
        }
    }

    #[test]
    fn licm_keeps_single_definition_live_after_zero_trip() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::LoopLt {
                    a: 4,
                    b: 4,
                    exit: 4,
                },
                Op::Add { dst: 2, a: 0, b: 5 },
                Op::LoopEnd { target: 1 },
                Op::StoreOutput { slot: 0, src: 2 },
            ],
            6,
            vec![(4, 0.0), (5, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32)];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(matches!(optimized.ops[2], Op::Add { dst: 2, .. }));
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
        assert_eq!(bits(b[0][0]), bits(Lane16::zero()));
    }

    #[test]
    fn licm_does_not_hoist_dynamically_indexed_registers() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mov { dst: 1, src: 5 },
                Op::LoopLt {
                    a: 1,
                    b: 6,
                    exit: 7,
                },
                Op::Add { dst: 2, a: 0, b: 6 },
                Op::LoadRegIndexed {
                    dst: 3,
                    base: 2,
                    idx: 5,
                    stride: 1,
                    len: 1,
                },
                Op::MaskedAdd { dst: 1, a: 1, b: 6 },
                Op::LoopEnd { target: 2 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            7,
            vec![(5, 0.0), (6, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32)];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(matches!(optimized.ops[3], Op::Add { dst: 2, .. }));
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
    }

    #[test]
    fn licm_preserves_inactive_quad_transcendental_values() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::LoadInput { dst: 1, slot: 1 },
                Op::LoopPush { cond: 1, exit: 7 },
                Op::Sin { dst: 2, src: 0 },
                Op::Mov { dst: 3, src: 2 },
                Op::MaskedMov { dst: 1, src: 4 },
                Op::LoopEnd { target: 2 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            5,
            vec![(4, 0.0)],
            Vec::new(),
        );
        let inputs = vec![
            lanes(|i| i as f32 * 0.1),
            lanes(|i| if i < 4 { f32::from_bits(u32::MAX) } else { 0.0 }),
        ];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
    }

    #[test]
    fn licm_preserves_read_before_definition() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mov { dst: 1, src: 4 },
                Op::Mov { dst: 3, src: 4 },
                Op::LoopLt {
                    a: 1,
                    b: 5,
                    exit: 8,
                },
                Op::MaskedAdd { dst: 3, a: 3, b: 2 },
                Op::Add { dst: 2, a: 0, b: 6 },
                Op::MaskedAdd { dst: 1, a: 1, b: 6 },
                Op::LoopEnd { target: 3 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            7,
            vec![(4, 0.0), (5, 2.0), (6, 1.0)],
            Vec::new(),
        );
        let inputs = vec![lanes(|i| i as f32 * 0.25)];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(matches!(optimized.ops[5], Op::Add { dst: 2, .. }));
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
    }

    #[test]
    fn licm_preserves_masked_move_inactive_lanes() {
        let raw = frag(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::LoadInput { dst: 1, slot: 1 },
                Op::LoopPush { cond: 1, exit: 7 },
                Op::MaskedMov { dst: 2, src: 0 },
                Op::Mov { dst: 3, src: 2 },
                Op::MaskedMov { dst: 1, src: 4 },
                Op::LoopEnd { target: 2 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            5,
            vec![(4, 0.0)],
            Vec::new(),
        );
        let inputs = vec![
            lanes(|i| i as f32 + 1.0),
            lanes(|i| {
                if i == 0 {
                    f32::from_bits(u32::MAX)
                } else {
                    0.0
                }
            }),
        ];
        let original = raw.unoptimized();
        let mut optimized = original.clone();
        super::hoist_loop_invariants(&mut optimized);
        assert!(optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedMov { dst: 2, .. })));
        let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
        let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
        assert_eq!(a[0][0].to_array()[0], 1.0);
        assert_eq!(a[0][0].to_array()[1], 0.0);
        let mut incorrect = original.clone();
        incorrect.ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::Mov { dst: 2, src: 0 },
            Op::LoopPush { cond: 1, exit: 7 },
            Op::Mov { dst: 3, src: 2 },
            Op::MaskedMov { dst: 1, src: 4 },
            Op::LoopEnd { target: 3 },
            Op::StoreOutput { slot: 0, src: 3 },
        ];
        let (wrong, _) = run_fragment(&incorrect, &[], &inputs, Lane16::all_ones());
        assert_ne!(bits(a[0][0]), bits(wrong[0][0]));
    }

    #[test]
    fn reduce_const_pow_replaces_integer_and_sqrt_exponents() {
        // Every cheap exact integer exponent, plus the `sqrt`/identity/zero special cases.
        for exp in [
            128.0f32, 64.0, 32.0, 16.0, 8.0, 5.0, 4.0, 2.0, 0.5, 1.0, 0.0,
        ] {
            let (raw, shader) = compile_frag(&pow_frag(exp));
            assert!(
                raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
                "pow({exp}) must start as a Pow: {:?}",
                raw.ops
            );
            assert!(
                !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
                "pow({exp}) kept a Pow: {:?}",
                shader.ops
            );
            let (out, alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());
            assert!(alive.all_true());
            let got = out[0][0].to_array();
            for (i, &value) in got.iter().enumerate() {
                let x = (i as f32 + 0.5) * 0.03125;
                let want = x.powf(exp);
                assert!(
                    (value - want).abs() <= 1e-5,
                    "pow({exp}) lane {i}: {value} vs {want}"
                );
            }
            let mut read = vec![false; shader.num_regs];
            for op in &shader.ops {
                op.mark_reads_into(&mut read, true);
            }
            let mut dead = Vec::new();
            let mut writes = Vec::new();
            for op in &shader.ops {
                writes.clear();
                op.collect_writes(&mut writes);
                for &r in &writes {
                    if !read.get(r as usize).copied().unwrap_or(true) {
                        dead.push(r);
                    }
                }
            }
            assert!(
                dead.is_empty(),
                "pow({exp}) left dead registers {dead:?}: {:?}",
                shader.ops
            );
        }
    }

    #[test]
    fn reduce_const_pow_keeps_non_integer_and_high_cost_exponents() {
        // `2.2` and `0.4545` are sRGB-ish fractional powers, `-1.25`/`-0.25` are neither
        // integers nor half-integers, and `200.5`/`200.0`/`255.0` sit outside the exact windows.
        for exp in [2.2f32, 0.4545, -1.25, -0.25, 200.5, 200.0, 255.0] {
            let (_, shader) = compile_frag(&pow_frag(exp));
            assert!(
                shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
                "pow({exp}) must stay a Pow: {:?}",
                shader.ops
            );
        }
    }

    #[test]
    fn reduce_const_pow_folds_schlick_fresnel() {
        // Three.js PBR writes the Schlick term as `pow(1.0 - ndv, 5.0)`, whose base is a temporary.
        let fs = r#"
            precision highp float;
            varying float v_ndv;
            void main() {
                float f = pow(1.0 - v_ndv, 5.0);
                gl_FragColor = vec4(f, 0.0, 0.0, 1.0);
            }
        "#;
        let (raw, shader) = compile_frag(fs);
        assert!(
            raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
            "{:?}",
            raw.ops
        );
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
            "{:?}",
            shader.ops
        );
        let inputs = vec![lanes(|i| (i as f32 + 0.5) / 16.0)];
        let (out, alive) = run_fragment(&shader, &[], &inputs, Lane16::all_ones());
        assert!(alive.all_true());
        let got = out[0][0].to_array();
        for (i, &value) in got.iter().enumerate() {
            let ndv = (i as f32 + 0.5) / 16.0;
            let want = (1.0 - ndv).powf(5.0);
            assert!((value - want).abs() <= 1e-6, "lane {i}: {value} vs {want}");
        }
    }

    #[test]
    fn reduce_const_pow_chain_never_clobbers_its_operand() {
        // `x = pow(x, n)` writes the operand register: only the last `Mul` may name it.
        for n in [2.0f32, 3.0, 5.0, 32.0, 127.0, 128.0] {
            let mut next = 4usize;
            let chain = super::pow_chain(n, 3, 3, &mut next).expect("a cheap integer exponent");
            assert_eq!(
                chain.len(),
                super::pow_mul_count(n as u32) as usize,
                "{chain:?}"
            );
            for (k, op) in chain.iter().enumerate() {
                let Op::Mul { dst, a, .. } = *op else {
                    panic!("not a Mul: {op:?}")
                };
                assert!(
                    k + 1 == chain.len() || dst != 3,
                    "pow({n}) clobbered x early: {chain:?}"
                );
                assert!(
                    a != 3 || dst != 3 || k + 1 == chain.len(),
                    "pow({n}) read x late: {chain:?}"
                );
            }
        }
    }

    #[test]
    fn reduce_const_pow_negative_chain_reciprocates_without_clobbering() {
        // `pow(x, -n)` is `1 / x` into a fresh register, then the positive chain into `dst`.
        let mut next = 4usize;
        let single = super::pow_neg_chain(1, 3, 3, 9, &mut next).expect("a cheap exponent");
        assert_eq!(single, vec![Op::Div { dst: 3, a: 9, b: 3 }], "pow(x, -1)");
        assert_eq!(next, 4, "pow(x, -1) allocated a register");
        for n in [2u32, 3, 5, 32, 127, 128] {
            let mut next = 4usize;
            let chain = super::pow_neg_chain(n, 3, 3, 9, &mut next).expect("a cheap exponent");
            let muls = super::pow_mul_count(n) as usize;
            assert_eq!(chain.len(), muls + 1, "pow(x, -{n}): {chain:?}");
            assert_eq!(next, 4 + muls, "pow(x, -{n}): {chain:?}");
            assert_eq!(
                chain[0],
                Op::Div { dst: 4, a: 9, b: 3 },
                "pow(x, -{n}): {chain:?}"
            );
            let (last, head) = chain.split_last().expect("a chain");
            for op in &head[1..] {
                assert!(matches!(op, Op::Mul { .. }), "not a Mul: {op:?}");
                assert!(
                    !super::op_writes_reg(op, 3),
                    "pow(x, -{n}) clobbered x: {chain:?}"
                );
            }
            assert!(
                super::op_writes_reg(last, 3),
                "pow(x, -{n}) missed dst: {chain:?}"
            );
        }
    }

    /// Monotone integer key: adjacent floats differ by one and `-0.0`/`+0.0` coincide.
    fn float_key(v: f32) -> i64 {
        let bits = i64::from(v.to_bits() as i32);
        if bits < 0 {
            i64::MIN - bits
        } else {
            bits
        }
    }

    fn assert_within_ulps(got: f32, want: f32, ulps: u64, what: &str) {
        if got.to_bits() == want.to_bits() {
            return;
        }
        assert!(
            got.is_finite() && want.is_finite(),
            "{what}: {got} vs {want}"
        );
        let distance = float_key(got).abs_diff(float_key(want));
        assert!(
            distance <= ulps,
            "{what}: {got} vs {want} is {distance} ULP apart"
        );
    }

    #[test]
    fn reduce_const_pow_folds_one_over_sqrt_of_a_pow_into_rsqrt() {
        // `pow(x, 0.5)` lowers to `Sqrt`, so the `1.0 / ...` around it must fuse into one `Rsqrt`.
        for body in ["1.0 / sqrt(x)", "1.0 / pow(x, 0.5)"] {
            let source = format!(
                "precision highp float; uniform float x; void main() {{ \
                 gl_FragColor = vec4({body}, 0.0, 0.0, 1.0); }}"
            );
            let (_, shader) = compile_frag(&source);
            let all: Vec<Op> = shader
                .setup_ops
                .iter()
                .chain(&shader.ops)
                .copied()
                .collect();
            assert!(
                !all.iter()
                    .any(|op| matches!(op, Op::Div { .. } | Op::Sqrt { .. } | Op::Pow { .. })),
                "{body}: {all:?}"
            );
            let rsqrt = all
                .iter()
                .filter(|op| matches!(op, Op::Rsqrt { .. }))
                .count();
            assert_eq!(rsqrt, 1, "{body}: {all:?}");
            for x in [0.0f32, 0.25, 2.0, 100.0] {
                let (out, _) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
                let got = out[0][0].to_array()[0];
                assert_within_ulps(got, 1.0 / x.sqrt(), 2, &format!("{body} at {x}"));
            }
        }
    }

    #[test]
    fn reduce_const_pow_integer_chains_match_powf_within_ulps() {
        // `x` is a uniform, so only the exponent is a draw constant and every lane is exercised.
        let values = [
            0.0f32, 1e-6, 0.0625, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 7.25, 100.0,
        ];
        // Squaring doubles the relative error, so `-128`'s eight squarings compound to 66 ULP
        // (measured); the exponents shaders use stay within 2, and `127`'s twelve `Mul`s within 4.
        let cases = [
            (-1.0f32, 2u64),
            (-2.0, 2),
            (-3.0, 2),
            (-0.5, 2),
            (-128.0, 128),
            (1.5, 2),
            (2.5, 2),
            (32.0, 2),
            (64.0, 2),
            (127.0, 8),
            (128.0, 2),
        ];
        for (exp, ulps) in cases {
            let source = format!(
                "precision highp float; uniform float x; void main() {{ \
                 gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
            );
            let (_, shader) = compile_frag(&source);
            assert!(
                !shader
                    .ops
                    .iter()
                    .chain(&shader.setup_ops)
                    .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
                "pow({exp}) kept a transcendental: {:?}",
                shader.ops
            );
            for &x in &values {
                let (out, alive) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
                assert!(alive.all_true());
                let got = out[0][0].to_array();
                let want = x.powf(exp);
                for (lane, value) in got.iter().enumerate() {
                    assert_within_ulps(*value, want, ulps, &format!("pow({x}, {exp}) lane {lane}"));
                }
            }
        }
    }

    /// `pow(x, ±(n + 0.5))` is `x^n * sqrt(x)`, and reciprocating first keeps the negative
    /// forms inside the `f32` range; `14.5` is Aquarium's `fogPower`.
    #[test]
    fn reduce_const_pow_lowers_every_half_integer_exponent() {
        let values = [
            0.0f32, 1e-6, 0.0625, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 7.25, 100.0,
        ];
        // Squaring doubles the relative error, so `±63.5`'s six squarings stay inside 64 ULP
        // (measured 35); `14.5` is 1 ULP, tighter than `exp2(14.5 * log2(x))` managed.
        let cases = [
            (-63.5f32, 64u64),
            (-3.5, 4),
            (1.5, 2),
            (2.5, 2),
            (14.5, 2),
            (63.5, 2),
            (127.5, 4),
        ];
        for (exp, ulps) in cases {
            let source = format!(
                "precision highp float; uniform float x; void main() {{ \
                 gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
            );
            let (_, shader) = compile_frag(&source);
            let all: Vec<Op> = shader
                .setup_ops
                .iter()
                .chain(&shader.ops)
                .copied()
                .collect();
            assert!(
                !all.iter()
                    .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
                "pow({exp}) kept a transcendental: {all:?}"
            );
            let roots = |want: fn(&Op) -> bool| all.iter().filter(|op| want(op)).count();
            if exp > 0.0 {
                assert_eq!(
                    roots(|op| matches!(op, Op::Sqrt { .. })),
                    1,
                    "pow({exp}): {all:?}"
                );
            } else {
                assert_eq!(
                    roots(|op| matches!(op, Op::Rsqrt { .. })),
                    1,
                    "pow({exp}): {all:?}"
                );
            }
            for &x in &values {
                let (out, alive) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
                assert!(alive.all_true());
                let want = x.powf(exp);
                for (lane, value) in out[0][0].to_array().iter().enumerate() {
                    assert_within_ulps(*value, want, ulps, &format!("pow({x}, {exp}) lane {lane}"));
                }
            }
        }
        for (exp, n) in [(14.5f32, 14u32), (127.5, 127), (-3.5, 3), (-63.5, 63)] {
            assert_eq!(
                super::half_pow_magnitude(exp),
                Some((n, exp < 0.0)),
                "pow({exp})"
            );
        }
        for exp in [
            0.5f32,
            -0.5,
            0.25,
            2.0,
            -3.0,
            14.3,
            200.5,
            f32::INFINITY,
            f32::NAN,
        ] {
            assert_eq!(super::half_pow_magnitude(exp), None, "pow({exp})");
        }
    }

    #[test]
    fn reduce_const_pow_negative_half_integer_reciprocates_before_the_chain() {
        // `pow(1e3, -14.5)` is ~3e-44; `x^n` first would overflow to `inf` and lose it.
        let mut next = 4usize;
        let (chain, created) =
            super::pow_half_chain(14, true, 3, 3, None, &mut next).expect("a cheap exponent");
        assert_eq!(created, Some(4), "materialized 1.0: {chain:?}");
        assert_eq!(chain[0], Op::Div { dst: 5, a: 4, b: 3 }, "{chain:?}");
        assert_eq!(
            chain[chain.len() - 1],
            Op::Mul {
                dst: 3,
                a: 6,
                b: 11
            },
            "{chain:?}"
        );
        assert_eq!(next, 12, "{chain:?}");
        let mut cached = 4usize;
        let (_, created) =
            super::pow_half_chain(2, true, 3, 3, Some(9), &mut cached).expect("a cheap exponent");
        assert_eq!(created, None, "a cached 1.0 is reused");
    }

    const AQUARIUM_LIT_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_normal;
uniform vec3 u_light;
uniform vec3 u_eye;
uniform float u_shininess;
uniform float u_fogPower;
uniform float u_useFog;
uniform float u_fog;
out vec4 fragColor;
void main(){
  vec3 h = normalize(normalize(u_light) + normalize(u_eye));
  float spec = pow(max(0.0, dot(v_normal, h)), u_shininess);
  vec3 color = vec3(spec);
  if (u_useFog > 0.5) { color *= pow(u_fog, u_fogPower); }
  fragColor = vec4(color, 1.0);
}
"#;

    #[test]
    fn constant_pow_exponents_specialize_and_lower_to_mul_chains() {
        let raw = crate::shader::glsl::compile_stage(
            AQUARIUM_LIT_FS,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("the lit fragment compiles");
        let slot = |name: &str| {
            u32::from(
                raw.reflection
                    .uniforms
                    .iter()
                    .find(|u| u.name == name)
                    .expect(name)
                    .offset,
            )
        };
        let (use_fog, shininess, fog_power) =
            (slot("u_useFog"), slot("u_shininess"), slot("u_fogPower"));
        let slots = super::branch_uniform_slots(&raw);
        assert_eq!(
            slots.first(),
            Some(&use_fog),
            "the `if` gate comes first: {slots:?}"
        );
        assert!(
            slots.contains(&shininess),
            "u_shininess is an exponent: {slots:?}"
        );
        assert!(
            slots.contains(&fog_power),
            "u_fogPower is an exponent: {slots:?}"
        );

        let pows = |shader: &CompiledShader| {
            shader
                .ops
                .iter()
                .chain(&shader.setup_ops)
                .filter(|op| matches!(op, Op::Pow { .. }))
                .count()
        };
        let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
        assert_eq!(pows(&plain), 2, "{:?}", plain.ops);
        let lit = super::specialize_uniforms(&raw, &[(shininess, 50.0), (fog_power, 14.5)])
            .expect("specialized");
        assert_eq!(pows(&lit), 0, "both exponents lowered: {:?}", lit.ops);
        // Negative control: `14.3` is neither an integer nor a half-integer, so it stays `Pow`.
        let odd = super::specialize_uniforms(&raw, &[(shininess, 14.3), (fog_power, 14.5)])
            .expect("specialized");
        assert_eq!(
            pows(&odd),
            1,
            "a non-half-integer exponent keeps its Pow: {:?}",
            odd.ops
        );

        let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        let (light, eye, fog) = (
            slot("u_light") as usize,
            slot("u_eye") as usize,
            slot("u_fog") as usize,
        );
        uniforms[light..light + 3].copy_from_slice(&[0.5, 0.75, 0.25]);
        uniforms[eye..eye + 3].copy_from_slice(&[0.0, 0.0, 1.0]);
        uniforms[use_fog as usize] = 1.0;
        uniforms[shininess as usize] = 50.0;
        uniforms[fog_power as usize] = 14.5;
        uniforms[fog] = 0.9;
        let inputs = vec![lanes(|i| (i as f32 + 0.5) / 16.0)];
        let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
        let (got, got_alive) = run_fragment(&lit, &uniforms, &inputs, Lane16::all_ones());
        assert_eq!(bits(want_alive), bits(got_alive));
        let mut worst = 0.0f32;
        for channel in 0..4 {
            let (a, b) = (want[0][channel].to_array(), got[0][channel].to_array());
            for i in 0..16 {
                worst = worst.max((a[i] - b[i]).abs());
            }
        }
        assert!(worst <= 1e-5, "specialized output differs by {worst}");
    }

    /// Aquarium's live `diffuse_fog` fragment stage (71 of its 132 draws), verbatim except for
    /// the ES3 spellings. `ambient`/`specular`/`lightColor` are per-material colors.
    const AQUARIUM_DIFFUSE_FOG_FS: &str = r#"#version 300 es
precision highp float;
uniform vec4 lightColor;
in vec4 v_position;
in vec2 v_texCoord;
in vec3 v_normal;
in vec3 v_surfaceToLight;
in vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
uniform float fogPower;
uniform float fogMult;
uniform float fogOffset;
uniform vec4 fogColor;
out vec4 fragColor;
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  outColor = mix(outColor, vec4(fogColor.rgb, diffuseColor.a),
   clamp(pow((v_position.z / v_position.w), fogPower) * fogMult - fogOffset,0.0,1.0));
  fragColor = outColor;
}
"#;

    #[test]
    fn aquarium_diffuse_fog_specializes_without_crowding_the_cache() {
        let raw = crate::shader::glsl::compile_stage(
            AQUARIUM_DIFFUSE_FOG_FS,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("the Aquarium diffuse_fog fragment compiles");
        let slot = |name: &str| {
            u32::from(
                raw.reflection
                    .uniforms
                    .iter()
                    .find(|u| u.name == name)
                    .expect(name)
                    .offset,
            )
        };
        let (shininess, fog_power) = (slot("shininess"), slot("fogPower"));
        let slots = super::branch_uniform_slots(&raw);
        assert_eq!(
            slots,
            [shininess, fog_power],
            "only the two exponents: {slots:?}"
        );
        // The per-material `vec4` colors must not key the four-entry specialization cache.
        for name in ["ambient", "specular", "lightColor", "fogColor"] {
            let base = slot(name);
            assert!(
                (base..base + 4).all(|s| !slots.contains(&s)),
                "{name} is a color and must not gate: {slots:?}"
            );
        }
        for &s in &slots {
            let owner =
                raw.reflection.uniforms.iter().find(|u| {
                    s >= u32::from(u.offset) && s < u32::from(u.offset) + u.array_len.max(1)
                });
            assert!(
                owner.is_none_or(|u| u.ty.scalar_count() == 1),
                "slot {s} belongs to a vector uniform: {slots:?}"
            );
        }

        let lit = super::specialize_uniforms(&raw, &[(shininess, 50.0), (fog_power, 14.5)])
            .expect("specialized");
        let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
        let pows = |shader: &CompiledShader| {
            shader
                .setup_ops
                .iter()
                .chain(&shader.ops)
                .filter(|op| matches!(op, Op::Pow { .. }))
                .count()
        };
        assert_eq!(
            pows(&plain),
            2,
            "both live exponents stay Pow before specialization"
        );
        assert_eq!(pows(&lit), 0, "both constant exponents lower");
        let all: Vec<Op> = lit.setup_ops.iter().chain(&lit.ops).copied().collect();
        assert!(
            !all.iter()
                .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
            "both constant exponents lower to exact chains: {all:?}"
        );
    }

    /// A scalar `Mul` gate is still worth specializing; a per-material `vec4` color is not.
    const SCALAR_VS_COLOR_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_normal;
uniform vec4 u_color;
uniform float u_weight;
uniform float u_useFog;
out vec4 fragColor;
void main(){
  vec3 n = normalize(v_normal);
  float l = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);
  vec4 c = u_color * (l * u_weight);
  if (u_useFog > 0.5) { c *= 0.5; }
  fragColor = c;
}
"#;

    #[test]
    fn branch_slots_keep_a_scalar_mul_gate_and_drop_a_color() {
        let raw = crate::shader::glsl::compile_stage(
            SCALAR_VS_COLOR_FS,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("the gated color fragment compiles");
        let slot = |name: &str| {
            u32::from(
                raw.reflection
                    .uniforms
                    .iter()
                    .find(|u| u.name == name)
                    .expect(name)
                    .offset,
            )
        };
        let (use_fog, weight, color) = (slot("u_useFog"), slot("u_weight"), slot("u_color"));
        let slots = super::branch_uniform_slots(&raw);
        assert_eq!(
            slots,
            [use_fog, weight],
            "the scalar gate stays, the color goes: {slots:?}"
        );
        assert!(
            (color..color + 4).all(|s| !slots.contains(&s)),
            "u_color is not a key"
        );
    }

    const CLIP_VS: &str = r#"
        attribute vec4 a_plane;
        attribute vec3 a_pos;
        varying vec4 v_plane;
        varying vec3 v_pos;
        void main() {
            v_plane = a_plane;
            v_pos = a_pos;
            gl_Position = vec4(a_pos.xy, 0.0, 1.0);
        }
    "#;

    const CLIP_FS: &str = r#"
        precision highp float;
        varying vec4 v_plane;
        varying vec3 v_pos;
        vec3 clipPlane(vec4 plane, vec3 p) {
            if (plane.x > 100.0) return p;
            if (dot(plane.xyz, p) + plane.w < 0.0) return p;
            return max(p, vec3(0.5));
        }
        void main() {
            vec3 p = clipPlane(v_plane, v_pos);
            gl_FragColor = vec4(p, 1.0);
        }
    "#;

    #[test]
    fn if_convert_exit_tail_depth0_and_depth1_parity() {
        let api = crate::shader::ir::GlApi::WebGl1;
        let linked = crate::shader::link::link_raw(
            crate::shader::glsl::compile_stage(CLIP_VS, ShaderStage::Vertex, api).expect("vs"),
            crate::shader::glsl::compile_stage(CLIP_FS, ShaderStage::Fragment, api).expect("fs"),
            &[],
        )
        .expect("links");
        // Lanes 0..3 take the outer early return, then lanes cycle through `p.z = -1, 0, 1` so the
        // tail's then arm and its fall-through arm both stay live at mask depth 1.
        let plane = |i: usize| [if i < 4 { 200.0 } else { 0.0 }, 0.0, 1.0, 0.5];
        let inputs: Vec<Lane16> = (0..7)
            .map(|slot: usize| {
                lanes(move |i| match slot {
                    0..=3 => plane(i)[slot],
                    _ => (i as i32 % 3) as f32 - 1.0,
                })
            })
            .collect();
        let optimized = differential(linked.fs, &[], &inputs, Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::EndIfExit { .. })),
            "the inlined exit tail must fold away: {:?}",
            optimized.ops
        );
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::IfCmp { .. })),
            "the tail comparison must fold into a `Select`: {:?}",
            optimized.ops
        );

        // The same tail at depth 0, where only the flag's constant `1.0` seed proves the arm split.
        // `with_prologue` prepends five ops, so the skip targets are absolute.
        let mut body = vec![
            Op::Mov { dst: 10, src: 5 },
            Op::Mov { dst: 20, src: 7 },
            Op::Mov { dst: 21, src: 7 },
            Op::Mov { dst: 22, src: 7 },
            Op::Mov { dst: 23, src: 7 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 6,
                skip: 15,
            },
            Op::Max {
                dst: 30,
                a: 0,
                b: 8,
            },
            Op::MaskedMov { dst: 20, src: 30 },
            Op::MaskedMov { dst: 21, src: 30 },
            Op::MaskedMov { dst: 10, src: 7 },
            Op::EndIfExit { flag: 10, skip: 19 },
            Op::Min {
                dst: 30,
                a: 0,
                b: 9,
            },
            Op::MaskedMov { dst: 20, src: 30 },
            Op::MaskedMov { dst: 21, src: 30 },
            Op::MaskPop,
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            32,
            vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.5)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::EndIfExit { .. })),
            "the depth-0 exit tail must fold away: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Select { .. })),
            "the depth-0 tail should merge through a `Select`: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn if_convert_exit_tail_refuses_discard_and_interior_jump() {
        let mut consts = super::RegMap::new(8);
        consts.insert(5, 1.0f32.to_bits());
        consts.insert(7, 0.0f32.to_bits());
        let tail = |body: Vec<Op>| -> Vec<Op> {
            let mut next = super::max_reg(&body);
            super::if_convert_exit_tails(&body, &mut next, &consts).unwrap_or(body)
        };
        // A `discard` retires lanes, so the arm cannot become a lane-wise `Select`.
        let discard = vec![
            Op::Mov { dst: 10, src: 5 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 6,
                skip: 3,
            },
            Op::Discard,
            Op::EndIfExit { flag: 10, skip: 5 },
            Op::Max {
                dst: 30,
                a: 0,
                b: 8,
            },
            Op::MaskPop,
        ];
        assert_eq!(
            tail(discard.clone()),
            discard,
            "a discard must keep the exit tail masked"
        );
        // An entry into the middle of an arm would skip the arm's other half.
        let entered = vec![
            Op::Mov { dst: 10, src: 5 },
            Op::Jump { target: 3 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 6,
                skip: 4,
            },
            Op::Max {
                dst: 30,
                a: 0,
                b: 8,
            },
            Op::EndIfExit { flag: 10, skip: 6 },
            Op::Min {
                dst: 30,
                a: 0,
                b: 9,
            },
            Op::MaskPop,
        ];
        assert_eq!(
            tail(entered.clone()),
            entered,
            "an interior jump target must keep the tail masked"
        );
    }

    #[test]
    fn if_convert_exit_tail_merges_a_live_flag_and_drops_a_dead_one() {
        let mut consts = super::RegMap::new(8);
        consts.insert(5, 1.0f32.to_bits());
        consts.insert(7, 0.0f32.to_bits());
        let tail = |after: Vec<Op>| -> Vec<Op> {
            let mut body = vec![
                Op::Mov { dst: 10, src: 5 },
                Op::IfCmp {
                    op: CmpOp::Lt,
                    a: 0,
                    b: 6,
                    skip: 3,
                },
                Op::MaskedMov { dst: 20, src: 2 },
                Op::EndIfExit { flag: 10, skip: 5 },
                Op::MaskedMov { dst: 20, src: 3 },
                Op::MaskPop,
            ];
            body.extend(after);
            let mut next = super::max_reg(&body);
            super::if_convert_exit_tails(&body, &mut next, &consts).unwrap_or(body)
        };
        let merges_flag = |ops: &[Op]| {
            ops.iter().any(|op| {
                matches!(
                    op,
                    Op::MaskedClearIf { dst: 10, .. } | Op::MaskedMov { dst: 10, .. }
                )
            })
        };
        // `MaskPop` reads nothing, so a flag nothing else reads needs no merge.
        let dead = tail(vec![Op::StoreOutput { slot: 0, src: 20 }]);
        assert!(
            !merges_flag(&dead),
            "a dead flag must not be merged: {dead:?}"
        );
        // The same tail with a later flag read keeps the merge.
        let live = tail(vec![
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 10 },
        ]);
        assert!(merges_flag(&live), "a live flag must merge: {live:?}");
    }

    /// Runs the constant fold and constant-branch fold over a bare shader.
    fn folded_shader(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> CompiledShader {
        let mut shader = compiled(ops, 40, consts);
        super::fold_constants(&mut shader, &mut super::Scratch::default());
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        shader
    }

    fn folded(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> Vec<Op> {
        folded_shader(ops, consts).ops
    }

    #[test]
    fn folds_constant_comparisons_into_masks() {
        let ops = vec![
            Op::Lt {
                dst: 10,
                a: 5,
                b: 6,
            },
            Op::Gt {
                dst: 11,
                a: 5,
                b: 6,
            },
            Op::Eq {
                dst: 12,
                a: 5,
                b: 5,
            },
            Op::Ne {
                dst: 13,
                a: 5,
                b: 5,
            },
            Op::And {
                dst: 14,
                a: 10,
                b: 11,
            },
            Op::Or {
                dst: 15,
                a: 10,
                b: 11,
            },
            Op::Not { dst: 16, src: 10 },
        ];
        let shader = folded_shader(ops, vec![(5, 1.0), (6, 2.0)]);
        let bits_of = |r: u16| {
            shader.ops.iter().find_map(|op| match *op {
                Op::Mov { dst, src } if dst == r => shader
                    .const_inits
                    .iter()
                    .find(|&&(cr, _)| cr == src)
                    .map(|&(_, v)| v.to_bits()),
                _ => None,
            })
        };
        assert_eq!(bits_of(10), Some(u32::MAX), "1 < 2 is true");
        assert_eq!(bits_of(11), Some(0), "1 > 2 is false");
        assert_eq!(bits_of(12), Some(u32::MAX), "1 == 1 is true");
        assert_eq!(bits_of(13), Some(0), "1 != 1 is false");
        assert_eq!(bits_of(14), Some(0), "true & false is false");
        assert_eq!(bits_of(15), Some(u32::MAX), "true | false is true");
        assert_eq!(bits_of(16), Some(0), "!true is false");
    }

    #[test]
    fn folds_constant_true_and_false_mask_branches() {
        // if (1 < 2) { r20 = c } else { r21 = c }
        let true_else = vec![
            Op::Lt {
                dst: 10,
                a: 5,
                b: 6,
            },
            Op::MaskPush { cond: 10, skip: 3 },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskElse { skip: 5 },
            Op::MaskedMov { dst: 21, src: 7 },
            Op::MaskPop,
        ];
        let out = folded(true_else, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
        assert!(
            !out.iter()
                .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop)),
            "the taken branch must unfold: {out:?}"
        );
        assert!(
            out.iter()
                .any(|op| matches!(op, Op::Mov { dst: 20, src: 7 })),
            "the taken arm must survive unmasked: {out:?}"
        );
        assert!(
            !out.iter().any(|op| matches!(op, Op::Mov { dst: 21, .. })),
            "the else arm must drop: {out:?}"
        );

        // if (1 > 2) { r20 = c } else { r21 = c }
        let false_else = vec![
            Op::Gt {
                dst: 10,
                a: 5,
                b: 6,
            },
            Op::MaskPush { cond: 10, skip: 3 },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskElse { skip: 5 },
            Op::MaskedMov { dst: 21, src: 7 },
            Op::MaskPop,
        ];
        let out = folded(false_else, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
        assert!(
            !out.iter()
                .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop)),
            "the skipped branch must unfold: {out:?}"
        );
        assert!(
            out.iter()
                .any(|op| matches!(op, Op::Mov { dst: 21, src: 7 })),
            "the else arm must become the taken arm: {out:?}"
        );
        assert!(
            !out.iter().any(|op| matches!(op, Op::Mov { dst: 20, .. })),
            "the then arm must drop: {out:?}"
        );
    }

    #[test]
    fn folds_constant_ifcmp_and_drops_a_skipped_body() {
        // A fused `if (1 < 2) r20 = c;` with no else.
        let taken = vec![
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 5,
                b: 6,
                skip: 2,
            },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskPop,
        ];
        let out = folded(taken, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
        assert!(
            !out.iter()
                .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPop)),
            "{out:?}"
        );
        assert!(
            out.iter()
                .any(|op| matches!(op, Op::Mov { dst: 20, src: 7 })),
            "{out:?}"
        );

        // A fused `if (1 > 2) r20 = c;` with no else: the body and pop both go.
        let skipped = vec![
            Op::IfCmp {
                op: CmpOp::Gt,
                a: 5,
                b: 6,
                skip: 2,
            },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskPop,
        ];
        let out = folded(skipped, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
        assert!(
            !out.iter()
                .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPop)),
            "{out:?}"
        );
        assert!(
            !out.iter().any(|op| matches!(op, Op::Mov { dst: 20, .. })),
            "{out:?}"
        );
    }

    #[test]
    fn refuses_to_fold_a_mask_condition_a_loop_mutates() {
        let all_ones = f32::from_bits(u32::MAX);
        // `r5` is a const init but the loop body overwrites it, so its value at the push is
        // loop-carried and must not be folded.
        let mutated = vec![
            Op::LoopPush { cond: 9, exit: 6 },
            Op::MaskPush { cond: 5, skip: 3 },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskPop,
            Op::Add { dst: 5, a: 1, b: 6 },
            Op::LoopEnd { target: 0 },
        ];
        let out = folded(
            mutated,
            vec![(5, all_ones), (6, 2.0), (7, 0.5), (9, all_ones)],
        );
        assert!(
            out.iter()
                .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
            "a loop-mutated condition must stay a branch: {out:?}"
        );

        // The same push with an untouched constant condition folds.
        let immutable = vec![
            Op::LoopPush { cond: 9, exit: 6 },
            Op::MaskPush { cond: 5, skip: 3 },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskPop,
            Op::Add { dst: 8, a: 1, b: 6 },
            Op::LoopEnd { target: 0 },
        ];
        let out = folded(
            immutable,
            vec![(5, all_ones), (6, 2.0), (7, 0.5), (9, all_ones)],
        );
        assert!(
            !out.iter().any(|op| matches!(op, Op::MaskPush { .. })),
            "an immutable condition inside a loop must fold: {out:?}"
        );
    }

    #[test]
    fn constant_branches_match_the_unoptimized_shader() {
        // `with_prologue` prepends five ops, so the skip targets are absolute.
        let mut body = vec![
            Op::Lt {
                dst: 10,
                a: 5,
                b: 6,
            },
            Op::MaskPush { cond: 10, skip: 8 },
            Op::MaskedMov { dst: 20, src: 7 },
            Op::MaskElse { skip: 10 },
            Op::MaskedMov { dst: 21, src: 7 },
            Op::MaskPop,
            Op::Gt {
                dst: 11,
                a: 5,
                b: 6,
            },
            Op::MaskPush { cond: 11, skip: 14 },
            Op::MaskedMov { dst: 22, src: 7 },
            Op::MaskElse { skip: 16 },
            Op::MaskedMov { dst: 23, src: 7 },
            Op::MaskPop,
        ];
        body.extend(stores(20));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 2.0), (7, 0.5)],
            Vec::new(),
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    }

    #[test]
    fn folds_a_constant_vec_select_to_a_vec_move() {
        let select = |cond: u16| {
            vec![Op::VecSelect {
                count: 2,
                dst: 20,
                cond,
                t: 10,
                f: 12,
            }]
        };
        // `cond = 0` takes the false arm.
        let out = folded(select(8), vec![(8, 0.0), (10, 1.0), (12, 2.0)]);
        assert!(
            out.iter().any(|op| matches!(
                op,
                Op::VecMov {
                    count: 2,
                    dst: 20,
                    src: 12
                }
            )),
            "a zero condition must pick the false arm: {out:?}"
        );
        // `cond = u32::MAX` takes the true arm.
        let out = folded(
            select(9),
            vec![(9, f32::from_bits(u32::MAX)), (10, 1.0), (12, 2.0)],
        );
        assert!(
            out.iter().any(|op| matches!(
                op,
                Op::VecMov {
                    count: 2,
                    dst: 20,
                    src: 10
                }
            )),
            "an all-ones condition must pick the true arm: {out:?}"
        );
    }

    #[test]
    fn reduces_a_division_by_a_setup_computed_value() {
        let mut shader = compiled(
            vec![Op::Div {
                dst: 10,
                a: 1,
                b: 8,
            }],
            20,
            Vec::new(),
        );
        shader.setup_ops = vec![Op::Mul { dst: 8, a: 5, b: 6 }];
        shader.uniform_inits = vec![(5, 0), (6, 1)];
        super::reduce_uniform_divs(&mut shader);
        assert!(
            shader.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
            "the per-fragment division must become a multiply: {:?}",
            shader.ops
        );
        assert!(
            shader
                .setup_ops
                .iter()
                .any(|op| matches!(op, Op::Div { b: 8, .. })),
            "the reciprocal must be computed in setup: {:?}",
            shader.setup_ops
        );
        assert!(
            shader.const_inits.iter().any(|&(_, v)| v == 1.0),
            "{:?}",
            shader.const_inits
        );

        // A setup value the body overwrites is not draw-invariant.
        let mut shader = compiled(
            vec![
                Op::Div {
                    dst: 10,
                    a: 1,
                    b: 8,
                },
                Op::Add { dst: 8, a: 1, b: 5 },
            ],
            20,
            Vec::new(),
        );
        shader.setup_ops = vec![Op::Mul { dst: 8, a: 5, b: 6 }];
        shader.uniform_inits = vec![(5, 0), (6, 1)];
        super::reduce_uniform_divs(&mut shader);
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::Div { b: 8, .. })),
            "a body-written divisor must keep its division: {:?}",
            shader.ops
        );
    }

    #[test]
    fn division_by_a_setup_value_matches_the_unoptimized_shader() {
        // d = u0 * u1 is hoisted; out = v0 / d.
        let mut body = vec![
            Op::Mul { dst: 8, a: 5, b: 6 },
            Op::Div {
                dst: 10,
                a: 1,
                b: 8,
            },
            Op::Mov { dst: 11, src: 7 },
            Op::Mov { dst: 12, src: 7 },
            Op::Mov { dst: 13, src: 7 },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            14,
            vec![(7, 0.0)],
            vec![(5, 0), (6, 1)],
        );
        let optimized = differential(
            raw,
            &[2.0, 3.0],
            &varyings(),
            Lane16::all_ones(),
            Some(1e-6),
        );
        assert!(
            optimized.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
            "the per-fragment division should be gone: {:?}",
            optimized.ops
        );
        assert!(
            optimized
                .setup_ops
                .iter()
                .any(|op| matches!(op, Op::Div { .. })),
            "the reciprocal should be computed in setup_ops: {:?}",
            optimized.setup_ops
        );
    }

    fn clustered(ops: Vec<Op>) -> Vec<Op> {
        super::vectorize_runs(&super::cluster_for_vectorization(&ops))
    }

    #[test]
    fn clusters_interleaved_scalar_ops_for_vectorization() {
        let adds = |dst: u16, a: u16, b: u16| Op::Add { dst, a, b };
        let muls = |dst: u16, a: u16, b: u16| Op::Mul { dst, a, b };
        let packed = clustered(vec![
            adds(10, 1, 2),
            muls(20, 5, 6),
            adds(11, 2, 3),
            muls(21, 7, 8),
            adds(12, 3, 4),
        ]);
        assert!(
            packed.iter().any(|op| matches!(
                op,
                Op::VecBin {
                    op: VecBinOp::Add,
                    count: 3,
                    dst: 10,
                    a: 1,
                    b: 2
                }
            )),
            "the interleaved adds should coalesce: {packed:?}"
        );

        // RAW: the middle op writes r2, which the second add reads.
        let raw = vec![adds(10, 1, 2), muls(2, 5, 6), adds(11, 2, 3)];
        assert_eq!(
            clustered(raw.clone()),
            raw,
            "a RAW conflict must block the reorder"
        );
        // WAR: the middle op reads r11, which the second add writes.
        let war = vec![adds(10, 1, 2), muls(20, 11, 6), adds(11, 2, 3)];
        assert_eq!(
            clustered(war.clone()),
            war,
            "a WAR conflict must block the reorder"
        );
        // WAW: the middle op writes r11, the second add's destination.
        let waw = vec![adds(10, 1, 2), muls(11, 5, 6), adds(11, 2, 3)];
        assert_eq!(
            clustered(waw.clone()),
            waw,
            "a WAW conflict must block the reorder"
        );
    }

    #[test]
    fn interleaved_clustering_matches_the_unoptimized_shader() {
        let mut body = vec![
            Op::Add {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Mul {
                dst: 20,
                a: 2,
                b: 6,
            },
            Op::Add {
                dst: 11,
                a: 2,
                b: 6,
            },
            Op::Mul {
                dst: 21,
                a: 3,
                b: 7,
            },
            Op::Add {
                dst: 12,
                a: 3,
                b: 7,
            },
            Op::Mov { dst: 13, src: 7 },
            Op::StoreOutput { slot: 4, src: 20 },
            Op::StoreOutput { slot: 5, src: 21 },
        ];
        body.extend(stores(10));
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 1.0), (6, 2.0), (7, 3.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBin {
                    op: VecBinOp::Add,
                    count: 3,
                    ..
                }
            )),
            "the interleaved adds should coalesce: {:?}",
            optimized.ops
        );
    }

    /// Many draw constants all read by the body: allocation pins one register per constant, so
    /// the shader overflows the 256-register fast path. Constants start above the prologue's
    /// registers so no load aliases them.
    fn overflow_body(count: u16) -> (Vec<Op>, Vec<(u16, f32)>) {
        let base = 20u16;
        let acc = base + count;
        let mut body = vec![Op::LoadInput {
            dst: acc + 2,
            slot: 0,
        }];
        for c in 4..count {
            body.push(Op::Add {
                dst: acc + 2,
                a: acc + 2,
                b: base + c,
            });
        }
        body.push(Op::StoreOutput {
            slot: 0,
            src: acc + 2,
        });
        body.push(Op::StoreOutput {
            slot: 1,
            src: base + count - 1,
        });
        body.push(Op::StoreOutput { slot: 2, src: 1 });
        body.push(Op::StoreOutput { slot: 3, src: 2 });
        let consts = (0..count).map(|c| (base + c, f32::from(c) * 0.5)).collect();
        (body, consts)
    }

    #[test]
    fn rematerializes_overflow_constants_onto_the_fast_path() {
        let (body, consts) = overflow_body(300);
        let raw = frag(with_prologue(body), 330, consts, Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        // 252 is `FAST_REG_LIMIT - 4` written literally: shrinking the margin must fail here.
        assert!(
            optimized.num_regs <= 252,
            "registers {} leave no margin below the 256 cap",
            optimized.num_regs
        );
        assert!(
            !optimized.const_pool.is_empty(),
            "cold constants should rematerialize"
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::LoadConst { .. })),
            "expected rematerialized splats: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn rematerializes_contiguous_ranges_without_splitting_them() {
        // r0/r1 hold 111.25/222.75 and feed one two-lane `VecBin`. They tie with every other
        // constant on use count and win the coldest-first order on register number, so a splat
        // could split this contiguous range: the whole run must be re-materialized in place,
        // lane by lane, or the second lane reads a stale register.
        let mut consts: Vec<(u16, f32)> = (0..300).map(|c| (c, f32::from(c) * 0.5)).collect();
        consts[0].1 = 111.25;
        consts[1].1 = 222.75;
        let mut ops = vec![
            Op::VecBin {
                op: VecBinOp::Add,
                count: 2,
                dst: 300,
                a: 0,
                b: 2,
            },
            Op::LoadInput { dst: 302, slot: 0 },
        ];
        for c in 4..300 {
            ops.push(Op::Add {
                dst: 302,
                a: 302,
                b: c,
            });
        }
        ops.push(Op::StoreOutput { slot: 0, src: 302 });
        ops.push(Op::StoreOutput { slot: 1, src: 300 });
        ops.push(Op::StoreOutput { slot: 2, src: 301 });
        ops.push(Op::StoreOutput { slot: 3, src: 299 });
        let build = |ops: Vec<Op>, const_inits: Vec<(u16, f32)>| CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops,
            num_regs: 303,
            const_inits,
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            id: super::next_shader_id(),
            reflection: ShaderReflection::default(),
        };
        let mut shader = build(ops.clone(), consts.clone());
        super::allocate_registers(&mut shader);
        assert!(shader.num_regs > 256, "the shader must start past the cap");
        let (before, before_alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());

        super::rematerialize_overflow_constants(&mut shader);
        assert!(shader.num_regs <= 256, "registers {}", shader.num_regs);
        for bits in [111.25f32.to_bits(), 222.75f32.to_bits()] {
            assert!(
                shader.const_pool.contains(&bits),
                "the coldest range lanes should splat"
            );
        }
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecBin { count: 2, .. })),
            "the two-lane range must survive: {:?}",
            shader.ops
        );
        verify(&shader).expect("the rematerialized shader verifies");
        let (after, after_alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());
        assert_eq!(bits(before_alive), bits(after_alive));
        for slot in 0..MAX_MRT_OUTPUTS {
            for c in 0..4 {
                assert_eq!(
                    bits(before[slot][c]),
                    bits(after[slot][c]),
                    "slot {slot} channel {c} changed"
                );
            }
        }
    }

    #[test]
    fn fuses_step_and_vectorizes_both_operand_orders() {
        // `step(edge, x)` lowers to `Ge` + `And(1.0)`; the fused form must keep edge and x in
        // that order and coalesce each call site into one vector op.
        let one = 6u16;
        let step = |d: u16, m: u16, x: u16, edge: u16| {
            [
                Op::Ge {
                    dst: m,
                    a: x,
                    b: edge,
                },
                Op::And {
                    dst: d,
                    a: m,
                    b: one,
                },
            ]
        };
        let inputs: Vec<Lane16> = (0..12)
            .map(|s| lanes(move |i| ((i * 7 + s * 3) % 11) as f32 * 0.25 - 1.0))
            .collect();
        let run = |body: Vec<Op>| {
            let mut body = body;
            for (slot, src) in (0u16..).zip([30u16, 31, 32, 1]) {
                body.push(Op::StoreOutput { slot, src });
            }
            let raw = frag(
                with_prologue(body),
                48,
                vec![(5, 0.5), (one, 1.0)],
                Vec::new(),
            );
            differential(raw, &[], &inputs, Lane16::all_ones(), None)
        };

        // step(vec3 edge, vec3 x)
        let mut body = (0..3u16)
            .map(|k| Op::LoadInput {
                dst: 20 + k,
                slot: 8 + k,
            })
            .collect::<Vec<_>>();
        for k in 0..3u16 {
            body.extend(step(30 + k, 40 + k, 20 + k, 1 + k));
        }
        let optimized = run(body);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBin {
                    op: VecBinOp::Step,
                    count: 3,
                    ..
                }
            )),
            "step(vec, vec) should coalesce: {:?}",
            optimized.ops
        );

        // step(float edge, vec3 x)
        let mut body = (0..3u16)
            .map(|k| Op::LoadInput {
                dst: 20 + k,
                slot: 8 + k,
            })
            .collect::<Vec<_>>();
        for k in 0..3u16 {
            body.extend(step(30 + k, 40 + k, 20 + k, 5));
        }
        let optimized = run(body);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBinS {
                    op: VecBinOp::StepR,
                    count: 3,
                    ..
                }
            )),
            "step(float, vec) should coalesce with the scalar edge: {:?}",
            optimized.ops
        );

        // step(vec3 edge, float x)
        let mut body = (0..3u16)
            .map(|k| Op::LoadInput {
                dst: 1 + k,
                slot: 8 + k,
            })
            .collect::<Vec<_>>();
        for k in 0..3u16 {
            body.extend(step(30 + k, 40 + k, 5, 1 + k));
        }
        let optimized = run(body);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBinS {
                    op: VecBinOp::Step,
                    count: 3,
                    ..
                }
            )),
            "step(vec, float) should coalesce with the scalar x: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn keeps_ge_when_the_mask_has_another_reader() {
        // The mask feeds a second op, so folding the pair would lose the `0.0` lanes.
        let body = vec![
            Op::Ge {
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::And {
                dst: 20,
                a: 10,
                b: 6,
            },
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 10 },
            Op::StoreOutput { slot: 2, src: 2 },
            Op::StoreOutput { slot: 3, src: 3 },
        ];
        let raw = frag(
            with_prologue(body),
            24,
            vec![(5, 0.5), (6, 1.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized.ops.iter().any(|op| matches!(op, Op::Step { .. })),
            "a live mask must keep the `Ge` + `And` pair: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn packs_transcendental_vec_un_ops() {
        let mut body = Vec::new();
        for (group, op) in [
            (
                10u16,
                (|dst, src| Op::Sin { dst, src }) as fn(u16, u16) -> Op,
            ),
            (20, |dst, src| Op::Exp { dst, src }),
            (30, |dst, src| Op::Exp2 { dst, src }),
            (40, |dst, src| Op::Cos { dst, src }),
        ] {
            for k in 0..3u16 {
                body.push(op(group + k, 1 + k));
            }
            // Sum the lanes so the whole run stays live.
            body.push(Op::Add {
                dst: group + 5,
                a: group,
                b: group + 1,
            });
            body.push(Op::Add {
                dst: group + 5,
                a: group + 5,
                b: group + 2,
            });
        }
        body.push(Op::StoreOutput { slot: 0, src: 15 });
        body.push(Op::StoreOutput { slot: 1, src: 25 });
        body.push(Op::StoreOutput { slot: 2, src: 35 });
        body.push(Op::StoreOutput { slot: 3, src: 45 });
        let raw = frag(with_prologue(body), 50, Vec::new(), Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        for op in [VecUnOp::Sin, VecUnOp::Exp, VecUnOp::Exp2, VecUnOp::Cos] {
            assert!(
                optimized
                    .ops
                    .iter()
                    .any(|candidate| matches!(candidate, Op::VecUn { op: kind, count: 3, .. } if *kind == op)),
                "{op:?} should coalesce: {:?}",
                optimized.ops
            );
        }
    }

    #[test]
    fn lowers_masked_moves_after_a_sample() {
        // Sampling reads lane values but never clears `alive`, so the folded constant-true
        // branch's masked moves may become plain moves.
        let body = vec![
            Op::Sample2D {
                dst: 6,
                sampler: 0,
                u: 1,
                v: 2,
            },
            Op::MaskPush { cond: 7, skip: 8 },
            Op::MaskedMov { dst: 20, src: 6 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 1 },
            Op::StoreOutput { slot: 2, src: 2 },
            Op::StoreOutput { slot: 3, src: 3 },
        ];
        let taken = f32::from_bits(u32::MAX);
        let raw = frag(with_prologue(body), 24, vec![(7, taken)], Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedMov { .. })),
            "a sample is not a lane kill: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn keeps_masked_moves_after_a_discard() {
        // A retired lane keeps its old value only through a masked write, so the pair must stay.
        let body = vec![
            Op::Discard,
            Op::MaskPush { cond: 7, skip: 9 },
            Op::MaskedMov { dst: 20, src: 1 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 1 },
            Op::StoreOutput { slot: 2, src: 2 },
            Op::StoreOutput { slot: 3, src: 3 },
        ];
        let taken = f32::from_bits(u32::MAX);
        let raw = frag(with_prologue(body), 24, vec![(7, taken)], Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskedMov { .. })),
            "a discard must keep the masked write: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn pack_transfer_runs_coalesces_adjacent_transfers() {
        let loads: Vec<Op> = (0..4u16)
            .map(|k| Op::LoadInput {
                dst: 10 + k,
                slot: 2 + k,
            })
            .collect();
        assert_eq!(
            super::pack_transfer_runs(loads, 16),
            vec![Op::VecLoadInput {
                dst: 10,
                slot: 2,
                count: 4
            }]
        );
        let stores: Vec<Op> = (0..3u16)
            .map(|k| Op::StoreOutput {
                slot: 5 + k,
                src: 20 + k,
            })
            .collect();
        assert_eq!(
            super::pack_transfer_runs(stores, 32),
            vec![Op::VecStoreOutput {
                src: 20,
                slot: 5,
                count: 3
            }]
        );
        // Two loads are enough to pack; a lone transfer stays scalar.
        let pair = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
        ];
        assert_eq!(
            super::pack_transfer_runs(pair, 2),
            vec![Op::VecLoadInput {
                dst: 0,
                slot: 0,
                count: 2
            }]
        );
        let single = vec![Op::LoadInput { dst: 0, slot: 0 }];
        assert_eq!(super::pack_transfer_runs(single.clone(), 2), single);
    }

    #[test]
    fn pack_transfer_runs_refuses_jump_entries_and_gaps() {
        // A jump into the middle of the run would skip the packed op's first lane.
        let entered = vec![
            Op::LoadInput { dst: 10, slot: 0 },
            Op::LoadInput { dst: 11, slot: 1 },
            Op::Jump { target: 1 },
        ];
        assert!(
            !super::pack_transfer_runs(entered.clone(), 16)
                .iter()
                .any(|op| matches!(op, Op::VecLoadInput { .. })),
            "a jump into the run must keep the scalar loads"
        );
        // A gap in either the register or the slot sequence is not one vec transfer.
        for ops in [
            vec![
                Op::LoadInput { dst: 10, slot: 0 },
                Op::LoadInput { dst: 12, slot: 1 },
            ],
            vec![
                Op::LoadInput { dst: 10, slot: 0 },
                Op::LoadInput { dst: 11, slot: 3 },
            ],
        ] {
            assert!(
                !super::pack_transfer_runs(ops.clone(), 16)
                    .iter()
                    .any(|op| matches!(op, Op::VecLoadInput { .. })),
                "gapped run {ops:?} must stay scalar"
            );
        }
    }

    #[test]
    fn dead_vertex_output_stores_are_dropped() {
        let ops = vec![
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 0, src: 12 },
        ];
        assert_eq!(
            super::eliminate_dead_output_stores(ops, ShaderStage::Vertex),
            vec![
                Op::StoreOutput { slot: 1, src: 11 },
                Op::StoreOutput { slot: 0, src: 12 }
            ]
        );
    }

    #[test]
    fn dead_output_store_elimination_keeps_early_exits_and_fragment_masks() {
        // The store before an early exit is observable when the exit is taken.
        let ops = vec![
            Op::StoreOutput { slot: 0, src: 10 },
            Op::ExitIf {
                cond: 1,
                flag: 2,
                skip: 3,
            },
            Op::StoreOutput { slot: 0, src: 12 },
        ];
        assert_eq!(
            super::eliminate_dead_output_stores(ops.clone(), ShaderStage::Vertex),
            ops
        );
        // Fragment stores are lane-masked, so an inactive lane keeps the earlier value.
        let ops = vec![
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 0, src: 12 },
        ];
        assert_eq!(
            super::eliminate_dead_output_stores(ops.clone(), ShaderStage::Fragment),
            ops
        );
    }

    #[test]
    fn pipeline_drops_overwritten_vertex_stores() {
        let raw = RawShader {
            stage: ShaderStage::Vertex,
            ops: vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mov { dst: 1, src: 0 },
                Op::StoreOutput { slot: 0, src: 0 },
                Op::StoreOutput { slot: 0, src: 1 },
            ],
            num_regs: 2,
            const_inits: Vec::new(),
            uniform_inits: Vec::new(),
            one_reg: 0,
            reflection: ShaderReflection::default(),
        };
        let shader = optimize_and_verify(raw).expect("optimizer accepts the vertex shader");
        let stores = shader
            .ops
            .iter()
            .filter(|op| matches!(op, Op::StoreOutput { slot: 0, .. }))
            .count();
        assert_eq!(
            stores, 1,
            "the overwritten store must be dropped: {:?}",
            shader.ops
        );
    }

    #[test]
    fn lhs_splat_sub_and_div_pack_into_reversed_vec_ops() {
        let sub = vec![
            Op::Sub {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Sub {
                dst: 11,
                a: 1,
                b: 3,
            },
            Op::Sub {
                dst: 12,
                a: 1,
                b: 4,
            },
        ];
        assert_eq!(
            super::try_vectorize(&sub),
            Some(Op::VecBinS {
                op: VecBinOp::SubR,
                count: 3,
                dst: 10,
                a: 2,
                s: 1
            })
        );
        let div = vec![
            Op::Div {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Div {
                dst: 11,
                a: 1,
                b: 3,
            },
        ];
        assert_eq!(
            super::try_vectorize(&div),
            Some(Op::VecBinS {
                op: VecBinOp::DivR,
                count: 2,
                dst: 10,
                a: 2,
                s: 1
            })
        );
        // Commutative scalar-on-the-left already packs with the scalar on the right.
        let mul = vec![
            Op::Mul {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Mul {
                dst: 11,
                a: 1,
                b: 3,
            },
            Op::Mul {
                dst: 12,
                a: 1,
                b: 4,
            },
        ];
        assert_eq!(
            super::try_vectorize(&mul),
            Some(Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 2,
                s: 1
            })
        );
        // A gapped lane sequence must not pack.
        let gapped = vec![
            Op::Sub {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Sub {
                dst: 11,
                a: 1,
                b: 5,
            },
        ];
        assert_eq!(super::try_vectorize(&gapped), None);
    }

    #[test]
    fn dot3_chain_fuses_and_respects_extra_reads() {
        let chain = vec![
            Op::Mul {
                dst: 10,
                a: 0,
                b: 4,
            },
            Op::MulAdd {
                dst: 11,
                a: 1,
                b: 5,
                c: 10,
            },
            Op::MulAdd {
                dst: 12,
                a: 2,
                b: 6,
                c: 11,
            },
        ];
        let mut reads = vec![0u32; 32];
        reads[10] = 1;
        reads[11] = 1;
        assert_eq!(
            super::fuse_dot3(chain.clone(), &reads),
            vec![Op::Dot3 {
                dst: 12,
                a: 0,
                b: 4
            }]
        );
        // Per-lane factor order may be swapped, since multiplication commutes.
        let swapped = vec![
            Op::Mul {
                dst: 10,
                a: 0,
                b: 4,
            },
            Op::MulAdd {
                dst: 11,
                a: 5,
                b: 1,
                c: 10,
            },
            Op::MulAdd {
                dst: 12,
                a: 2,
                b: 6,
                c: 11,
            },
        ];
        assert_eq!(
            super::fuse_dot3(swapped, &reads),
            vec![Op::Dot3 {
                dst: 12,
                a: 0,
                b: 4
            }]
        );
        // An intermediate read elsewhere keeps the chain scalar.
        let mut extra = reads.clone();
        extra[10] = 2;
        assert_eq!(super::fuse_dot3(chain.clone(), &extra), chain);
        // A factor range that names a partial sum would read the overwritten value.
        let aliased = vec![
            Op::Mul {
                dst: 10,
                a: 0,
                b: 4,
            },
            Op::MulAdd {
                dst: 11,
                a: 10,
                b: 5,
                c: 10,
            },
            Op::MulAdd {
                dst: 12,
                a: 2,
                b: 6,
                c: 11,
            },
        ];
        assert_eq!(super::fuse_dot3(aliased.clone(), &reads), aliased);
    }

    #[test]
    fn lhs_splat_and_dot3_chains_match_the_unoptimized_shader() {
        // r20..22 = 1.5 - v0..2, then dot(r20..22, v1..3) folded through two `MulAdd`s.
        let mut body: Vec<Op> = (0..3u16)
            .map(|k| Op::Sub {
                dst: 20 + k,
                a: 6,
                b: 1 + k,
            })
            .collect();
        body.push(Op::Mul {
            dst: 23,
            a: 20,
            b: 1,
        });
        body.push(Op::MulAdd {
            dst: 24,
            a: 21,
            b: 2,
            c: 23,
        });
        body.push(Op::MulAdd {
            dst: 25,
            a: 22,
            b: 3,
            c: 24,
        });
        body.extend((0..3u16).map(|k| Op::StoreOutput {
            slot: k,
            src: 20 + k,
        }));
        body.push(Op::StoreOutput { slot: 3, src: 25 });
        let raw = frag(with_prologue(body), 26, vec![(6, 1.5)], Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBinS {
                    op: VecBinOp::SubR,
                    ..
                }
            )),
            "scalar-on-the-left subtraction should pack: {:?}",
            optimized.ops
        );
        assert!(
            optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
            "the mul/muladd chain should fuse into one dot: {:?}",
            optimized.ops
        );
    }

    fn indexed_loads(shader: &CompiledShader) -> usize {
        shader
            .ops
            .iter()
            .chain(&shader.setup_ops)
            .filter(|op| matches!(op, Op::LoadUniformIndexed { .. }))
            .count()
    }

    #[test]
    fn dynamic_uniform_float_array_uses_one_indexed_load() {
        let (raw, shader) = compile_frag(
            "precision highp float;
             uniform float u_arr[4];
             void main() {
                 int i = int(gl_FragCoord.x);
                 gl_FragColor = vec4(u_arr[i], 0.0, 0.0, 1.0);
             }",
        );
        assert!(raw
            .ops
            .iter()
            .any(|op| matches!(op, Op::LoadUniformIndexed { .. })));
        assert!(
            !raw.ops.iter().any(|op| matches!(op, Op::Select { .. })),
            "{:?}",
            raw.ops
        );
        assert_eq!(indexed_loads(&shader), 1, "{:?}", shader.ops);
        let uniforms = [10.0f32, 20.0, 30.0, 40.0];
        let (out, alive) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
        assert!(alive.all_true());
        let want = [
            10.0f32, 20.0, 30.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0,
            40.0, 40.0,
        ];
        assert_eq!(out[0][0].to_array(), want);
    }

    #[test]
    fn dynamic_uniform_vec3_array_loads_each_component() {
        let (_, shader) = compile_frag(
            "precision highp float;
             uniform vec3 u_arr[4];
             void main() {
                 int i = int(gl_FragCoord.x);
                 gl_FragColor = vec4(u_arr[i], 1.0);
             }",
        );
        assert_eq!(indexed_loads(&shader), 3, "{:?}", shader.ops);
        let uniforms: Vec<f32> = (0..12).map(|j| j as f32).collect();
        let (out, _) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
        for lane in 0..16usize {
            let k = lane.min(3);
            for (c, channel) in out[0].iter().take(3).enumerate() {
                assert_eq!(
                    channel.to_array()[lane],
                    (3 * k + c) as f32,
                    "lane {lane} component {c}"
                );
            }
        }
    }

    #[test]
    fn dynamic_uniform_mat4_array_loads_each_component() {
        let (_, shader) = compile_frag(
            "precision highp float;
             uniform mat4 u_bones[4];
             void main() {
                 int i = int(gl_FragCoord.x);
                 gl_FragColor = u_bones[i] * vec4(1.0, 2.0, 3.0, 4.0);
             }",
        );
        assert_eq!(indexed_loads(&shader), 16, "{:?}", shader.ops);
        let uniforms: Vec<f32> = (0..64).map(|j| j as f32 * 0.5).collect();
        let (out, _) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
        let weights = [1.0f32, 2.0, 3.0, 4.0];
        for lane in 0..16usize {
            let k = lane.min(3);
            for r in 0..4 {
                let want: f32 = (0..4)
                    .map(|c| uniforms[k * 16 + c * 4 + r] * weights[c])
                    .sum();
                let got = out[0][r].to_array()[lane];
                assert!(
                    (got - want).abs() < 1e-4,
                    "lane {lane} row {r}: {got} vs {want}"
                );
            }
        }
    }

    #[test]
    fn dynamic_uniform_index_clamps_out_of_bounds() {
        let uniforms = [10.0f32, 20.0, 30.0, 40.0];
        for (delta, want) in [(100, 40.0f32), (-100, 10.0)] {
            let src = format!(
                "precision highp float;
                 uniform float u_arr[4];
                 void main() {{
                     int i = int(gl_FragCoord.x) + {delta};
                     gl_FragColor = vec4(u_arr[i], 0.0, 0.0, 1.0);
                 }}"
            );
            let (_, shader) = compile_frag(&src);
            let (out, alive) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
            assert!(alive.all_true());
            assert_eq!(out[0][0].to_array(), [want; 16], "delta {delta}");
        }
    }

    #[test]
    fn coalesces_shared_mul_add_runs_into_two_vec_bins() {
        // r0..2 = v0..2, r4 = v3, r5 = v3; each lane is `a_k * r4 + r5`, so the shared addend
        // has no `VecFmaddS` form and must pack as `VecBinS{Mul}` then `VecBinS{Add}`.
        let mut ops: Vec<Op> = (0..3u16)
            .map(|k| Op::LoadInput { dst: k, slot: k })
            .collect();
        ops.push(Op::LoadInput { dst: 4, slot: 3 });
        ops.push(Op::LoadInput { dst: 5, slot: 3 });
        for k in 0..3u16 {
            ops.push(Op::MulAdd {
                dst: 10 + k,
                a: k,
                b: 4,
                c: 5,
            });
        }
        ops.extend((0..3u16).map(|k| Op::StoreOutput {
            slot: k,
            src: 10 + k,
        }));
        ops.push(Op::StoreOutput { slot: 3, src: 10 });
        let raw = frag(ops, 13, Vec::new(), Vec::new());
        let inputs: Vec<Lane16> = (0..4)
            .map(|s| lanes(|i| 0.5 + s as f32 + i as f32 * 0.25))
            .collect();
        let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MulAdd { .. })),
            "shared-addend muladds should pack: {:?}",
            optimized.ops
        );
        let count = |kind: VecBinOp| {
            optimized
                .ops
                .iter()
                .filter(|op| matches!(op, Op::VecBinS { op, count: 3, .. } if *op == kind))
                .count()
        };
        assert_eq!(
            (count(VecBinOp::Mul), count(VecBinOp::Add)),
            (1, 1),
            "{:?}",
            optimized.ops
        );
    }

    #[test]
    fn loop_top_flag_rearm_survives_copy_propagation() {
        // `for (i = 0; i < u_n; i++) { if (i == 3) continue; acc += 1; }`, with the loop's
        // `iterating` gate re-armed by a plain `Mov` at the top and cleared by the continue.
        let body = vec![
            Op::Mov { dst: 6, src: 5 },
            Op::Mov { dst: 7, src: 5 },
            Op::Lt { dst: 8, a: 7, b: 0 },
            Op::LoopPush { cond: 8, exit: 17 },
            Op::Mov { dst: 10, src: 9 },
            Op::Eq {
                dst: 12,
                a: 7,
                b: 11,
            },
            Op::MaskPush { cond: 12, skip: 8 },
            Op::MaskedMov { dst: 10, src: 5 },
            Op::MaskPop,
            Op::MaskPush { cond: 10, skip: 12 },
            Op::Add {
                dst: 14,
                a: 6,
                b: 10,
            },
            Op::MaskedMov { dst: 6, src: 14 },
            Op::MaskPop,
            Op::Mov { dst: 15, src: 7 },
            Op::Add {
                dst: 16,
                a: 7,
                b: 9,
            },
            Op::MaskedMov { dst: 7, src: 16 },
            Op::LoopEnd { target: 2 },
            Op::Mov { dst: 1, src: 6 },
            Op::ReturnVec4 { src: 1 },
        ];
        let raw = frag(body, 17, vec![(5, 0.0), (9, 1.0), (11, 3.0)], vec![(0, 0)]);
        let optimized = optimize_and_verify(raw).expect("optimizer accepts the shader");
        let gate = optimized
            .ops
            .iter()
            .find_map(|op| match *op {
                Op::ExitIfCmp { flag, .. }
                | Op::ExitIf { flag, .. }
                | Op::EndIfExit { flag, .. } => Some(flag),
                _ => None,
            })
            .expect("the continue lowers to an exit gate");
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(*op, Op::Mov { dst, .. } if dst == gate)),
            "the loop-top re-arm must not be folded into the gate's constant: {:?}",
            optimized.ops
        );
        let (out, alive) = run_fragment(&optimized, &[8.0], &[], Lane16::all_ones());
        assert!(alive.all_true());
        assert_eq!(out[0][0].to_array()[0], 7.0, "continue skips only i == 3");
    }

    #[test]
    fn copy_propagation_keeps_read_modify_write_gate_flags() {
        // `ExitIf`, `ExitIfCmp` and `EndIfExit` read and write `flag`; rewriting the read to
        // the preceding copy's source would retarget the write at the constant register.
        let ops = vec![
            Op::Mov { dst: 10, src: 9 },
            Op::ExitIf {
                cond: 7,
                flag: 10,
                skip: 2,
            },
            Op::ExitIfCmp {
                op: CmpOp::Eq,
                a: 7,
                b: 8,
                flag: 10,
                skip: 3,
            },
            Op::EndIfExit { flag: 10, skip: 4 },
        ];
        let mut optimized = ops.clone();
        super::propagate_copies(&mut optimized, &mut super::Scratch::default());
        assert_eq!(optimized, ops);
    }

    #[test]
    fn ten_thousand_op_straight_line_block_optimizes_quickly() {
        // Every `t_k = a_k * b_k` has one use, far after its definition, so the `MulAdd`
        // fusion scan must stop at its local window instead of rescanning the block.
        let n = 5_000u16;
        let mut ops = vec![Op::Mov { dst: 1, src: 0 }];
        ops.extend((0..n).map(|k| Op::Mul {
            dst: n + k,
            a: k,
            b: k + 1,
        }));
        ops.extend((0..n).map(|k| Op::Add {
            dst: 1,
            a: 1,
            b: n + k,
        }));
        ops.push(Op::StoreOutput { slot: 0, src: 1 });
        assert!(
            ops.len() >= 10_000,
            "the block must be 10k ops: {}",
            ops.len()
        );
        let started = std::time::Instant::now();
        let optimized = optimize_and_verify(frag(ops, 2 * n, Vec::new(), Vec::new()))
            .expect("a 10k-op straight-line block optimizes");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}"
        );
        assert!(optimized.ops.len() <= 10_010, "{}", optimized.ops.len());
    }

    #[test]
    fn constant_branches_fold_every_arm_shape_in_one_sweep() {
        let truthy = vec![(0u16, f32::from_bits(u32::MAX))];
        // Taken, no `else`: the push and the pop go, and the body's masked move is unmasked.
        let mut shader = compiled_shader(
            vec![
                Op::MaskPush { cond: 0, skip: 2 },
                Op::MaskedMov { dst: 5, src: 6 },
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 5 },
            ],
            8,
            truthy.clone(),
        );
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        assert_eq!(
            shader.ops,
            vec![
                Op::Mov { dst: 5, src: 6 },
                Op::StoreOutput { slot: 0, src: 5 }
            ]
        );

        // Taken with an `else`: only the then arm survives, and its masked move is unmasked.
        let mut shader = compiled_shader(
            vec![
                Op::MaskPush { cond: 0, skip: 2 },
                Op::MaskedMov { dst: 5, src: 6 },
                Op::MaskElse { skip: 4 },
                Op::MaskedMov { dst: 7, src: 8 },
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 5 },
            ],
            9,
            truthy,
        );
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        assert_eq!(
            shader.ops,
            vec![
                Op::Mov { dst: 5, src: 6 },
                Op::StoreOutput { slot: 0, src: 5 }
            ]
        );

        // Not taken with an `else`: the then arm goes and the else arm's move is unmasked.
        let mut shader = compiled_shader(
            vec![
                Op::MaskPush { cond: 0, skip: 2 },
                Op::MaskedMov { dst: 5, src: 6 },
                Op::MaskElse { skip: 4 },
                Op::MaskedMov { dst: 7, src: 8 },
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 7 },
            ],
            9,
            vec![(0u16, 0.0)],
        );
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        assert_eq!(
            shader.ops,
            vec![
                Op::Mov { dst: 7, src: 8 },
                Op::StoreOutput { slot: 0, src: 7 }
            ]
        );

        // A retired lane keeps the surviving arm masked: `discard` before the branch means the
        // push may have masked lanes, so the write must stay conditional.
        let mut shader = compiled_shader(
            vec![
                Op::Discard,
                Op::MaskPush { cond: 0, skip: 3 },
                Op::MaskedMov { dst: 5, src: 6 },
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 5 },
            ],
            8,
            vec![(0u16, f32::from_bits(u32::MAX))],
        );
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        assert_eq!(
            shader.ops,
            vec![
                Op::Discard,
                Op::MaskedMov { dst: 5, src: 6 },
                Op::StoreOutput { slot: 0, src: 5 }
            ]
        );

        // A constant branch inside a kept arm folds on the next sweep, where its own depth is 0,
        // so its masked move is unmasked too.
        let mut shader = compiled_shader(
            vec![
                Op::MaskPush { cond: 0, skip: 4 },
                Op::MaskPush { cond: 0, skip: 3 },
                Op::MaskedMov { dst: 5, src: 6 },
                Op::MaskPop,
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 5 },
            ],
            8,
            vec![(0u16, f32::from_bits(u32::MAX))],
        );
        super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
        assert_eq!(
            shader.ops,
            vec![
                Op::Mov { dst: 5, src: 6 },
                Op::StoreOutput { slot: 0, src: 5 }
            ]
        );
    }

    #[test]
    fn ten_thousand_ops_of_dead_branches_fold_in_one_sweep() {
        // Every `if (0.0)` is a `MaskPush` over a constant-false register. One sweep collects all
        // of them and compacts once, instead of cloning and rescanning the stream per branch.
        let branches = 2_500u16;
        let mut ops = Vec::with_capacity(branches as usize * 4 + 1);
        for k in 0..branches {
            let dst = 10 + k;
            let at = ops.len() as u32;
            ops.push(Op::MaskPush {
                cond: 0,
                skip: at + 3,
            });
            ops.push(Op::Mov { dst, src: dst + 1 });
            ops.push(Op::Mov {
                dst: dst + 1,
                src: dst,
            });
            ops.push(Op::MaskPop);
        }
        ops.push(Op::StoreOutput { slot: 0, src: 1 });
        assert!(
            ops.len() >= 10_000,
            "the block must be 10k ops: {}",
            ops.len()
        );
        let started = std::time::Instant::now();
        let optimized =
            optimize_and_verify(frag(ops, 2 * branches + 16, vec![(0, 0.0)], Vec::new()))
                .expect("a 10k-op dead-branch shader optimizes");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "took {elapsed:?}"
        );
        assert!(
            !optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskPop)),
            "every constant branch folds: {} ops left",
            optimized.ops.len()
        );
    }

    #[test]
    fn many_masked_ifs_in_one_loop_convert_in_bounded_time() {
        // A chain of 2 000 masked `if`s in one loop: the taint closure used to re-scan the whole
        // body once per register it added. The worklist visits each op once and stops at
        // `MAX_IF_TAINT`, so the pass stays linear in the ops it actually touches.
        let count = 2_000u16;
        let mut ops = Vec::with_capacity(count as usize * 4 + 2);
        ops.push(Op::LoopPush {
            cond: 1,
            exit: 4 * u32::from(count) + 2,
        });
        for k in 0..count {
            let dst = 10 + k;
            let at = ops.len() as u32;
            ops.push(Op::MaskPush {
                cond: 2,
                skip: at + 2,
            });
            ops.push(Op::MaskedAdd {
                dst,
                a: dst,
                b: dst + 1,
            });
            ops.push(Op::MaskPop);
            ops.push(Op::Add {
                dst: dst + 1,
                a: dst,
                b: 3,
            });
        }
        ops.push(Op::LoopEnd { target: 0 });
        let mut next = 10 + count as usize + 2;
        let started = std::time::Instant::now();
        let out = super::if_convert(&ops, &mut next, &[], true, &mut super::RegRefs::default())
            .expect("the shader has `MaskPush` heads");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "took {elapsed:?}"
        );
        assert_eq!(
            out.len(),
            ops.len(),
            "the taint chain exceeds MAX_IF_TAINT, so nothing converts"
        );
        assert!(out.iter().any(|op| matches!(op, Op::LoopEnd { .. })));
    }

    #[test]
    fn fuse_mul_add_scans_only_its_local_window() {
        let n = 5_000u16;
        let mut ops = vec![Op::Mov { dst: 1, src: 0 }];
        ops.extend((0..n).map(|k| Op::Mul {
            dst: n + k,
            a: k,
            b: k + 1,
        }));
        ops.extend((0..n).map(|k| Op::Add {
            dst: 1,
            a: 1,
            b: n + k,
        }));
        let regs = 2 * n as usize;
        let use_count = super::count_reads(&ops, regs);
        let write_count = super::count_writes(&ops, regs);
        let started = std::time::Instant::now();
        let fused = super::fuse_mul_add(ops.clone(), &use_count, &write_count);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "took {elapsed:?}"
        );
        assert_eq!(
            fused.len(),
            ops.len(),
            "every use is outside the local window"
        );
    }

    #[test]
    fn mix_and_clamp_fusion_rejects_clobbered_temps() {
        let reads = vec![1u32; 64];
        let mix = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 2,
                dst: 40,
                a: 21,
                b: 20,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 30,
                a: 40,
                s: 22,
                c: 20,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(mix.0, mix.1, &reads),
            Some(Op::VecMixS {
                dst: 30,
                a: 20,
                b: 21,
                t: 22,
                count: 2
            })
        );
        // Negative controls: a temp that aliases `t` or `a`, a count mismatch, a second read, and
        // a clamp whose temp aliases `hi` must all stay as the two-op lowering.
        let clobber_t = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 2,
                dst: 22,
                a: 21,
                b: 20,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 30,
                a: 22,
                s: 22,
                c: 20,
            },
        );
        assert_eq!(super::fuse_mix_pair(clobber_t.0, clobber_t.1, &reads), None);
        let clobber_a = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 2,
                dst: 20,
                a: 21,
                b: 20,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 30,
                a: 20,
                s: 22,
                c: 20,
            },
        );
        assert_eq!(super::fuse_mix_pair(clobber_a.0, clobber_a.1, &reads), None);
        let count_mismatch = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 3,
                dst: 40,
                a: 21,
                b: 20,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 30,
                a: 40,
                s: 22,
                c: 20,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(count_mismatch.0, count_mismatch.1, &reads),
            None
        );
        let mut twice = reads.clone();
        twice[41] = 2;
        assert_eq!(super::fuse_mix_pair(mix.0, mix.1, &twice), None);
        let clamp = (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 40,
                a: 20,
                s: 22,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 30,
                a: 40,
                s: 23,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(clamp.0, clamp.1, &reads),
            Some(Op::VecClampS {
                dst: 30,
                src: 20,
                lo: 22,
                hi: 23,
                count: 2
            })
        );
        let clamp_hi = (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 23,
                a: 20,
                s: 22,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 30,
                a: 23,
                s: 23,
            },
        );
        assert_eq!(super::fuse_mix_pair(clamp_hi.0, clamp_hi.1, &reads), None);
    }

    /// Runs `ops` on the real VM (fast path) and returns every output lane's bits.
    fn output_bits(ops: Vec<Op>, inputs: &[Lane16]) -> Vec<[u32; 16]> {
        let mut shader = frag(ops, 64, Vec::new(), Vec::new()).unoptimized();
        shader.reflection.builtin_mask = loaded_builtin_mask(&shader.ops);
        let (out, _) = run_fragment(&shader, &[], inputs, Lane16::all_ones());
        out.iter().flatten().map(|lane| bits(*lane)).collect()
    }

    #[test]
    fn mix_and_clamp_fusion_rejects_a_destination_that_clobbers_a_source() {
        let reads = vec![1u32; 64];
        // mix: `dst = a + 1` writes `a`'s next lane before the fused loop reads it.
        let mix_over_a = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 4,
                dst: 60,
                a: 25,
                b: 24,
            },
            Op::VecFmaddS {
                count: 4,
                dst: 21,
                a: 60,
                s: 40,
                c: 24,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(mix_over_a.0, mix_over_a.1, &reads),
            None
        );
        // mix: `t` inside `dst..dst + count` with `dst` disjoint from both vector sources.
        let mix_t_in_dst = (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 4,
                dst: 60,
                a: 30,
                b: 35,
            },
            Op::VecFmaddS {
                count: 4,
                dst: 21,
                a: 60,
                s: 22,
                c: 35,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(mix_t_in_dst.0, mix_t_in_dst.1, &reads),
            None
        );
        // clamp: `dst = src + 1`.
        let clamp_over_src = (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 4,
                dst: 60,
                a: 20,
                s: 40,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 4,
                dst: 21,
                a: 60,
                s: 41,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(clamp_over_src.0, clamp_over_src.1, &reads),
            None
        );
        // clamp: `lo` inside `dst..dst + count`.
        let clamp_lo_in_dst = (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 4,
                dst: 60,
                a: 20,
                s: 41,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 4,
                dst: 40,
                a: 60,
                s: 50,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(clamp_lo_in_dst.0, clamp_lo_in_dst.1, &reads),
            None
        );
        // clamp: `hi` inside `dst..dst + count`.
        let clamp_hi_in_dst = (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 4,
                dst: 60,
                a: 20,
                s: 30,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 4,
                dst: 40,
                a: 60,
                s: 42,
            },
        );
        assert_eq!(
            super::fuse_mix_pair(clamp_hi_in_dst.0, clamp_hi_in_dst.1, &reads),
            None
        );
    }

    #[test]
    fn allowed_mix_and_clamp_fusions_match_the_unfused_vm() {
        let reads = vec![1u32; 64];
        let inputs = varyings();
        let load = [
            Op::VecLoadInput {
                dst: 20,
                slot: 0,
                count: 4,
            },
            Op::VecLoadInput {
                dst: 24,
                slot: 1,
                count: 4,
            },
            Op::VecLoadInput {
                dst: 28,
                slot: 2,
                count: 4,
            },
            Op::VecLoadInput {
                dst: 32,
                slot: 3,
                count: 4,
            },
        ];
        // (pair, dst, extra register to compare): disjoint, exact `dst == a`, and `dst == b`.
        let cases: [(Op, Op, u16); 5] = [
            (
                Op::VecBin {
                    op: VecBinOp::Sub,
                    count: 4,
                    dst: 60,
                    a: 24,
                    b: 20,
                },
                Op::VecFmaddS {
                    count: 4,
                    dst: 40,
                    a: 60,
                    s: 28,
                    c: 20,
                },
                40,
            ),
            (
                Op::VecBin {
                    op: VecBinOp::Sub,
                    count: 4,
                    dst: 60,
                    a: 24,
                    b: 20,
                },
                Op::VecFmaddS {
                    count: 4,
                    dst: 20,
                    a: 60,
                    s: 28,
                    c: 20,
                },
                20,
            ),
            (
                Op::VecBin {
                    op: VecBinOp::Sub,
                    count: 4,
                    dst: 60,
                    a: 24,
                    b: 20,
                },
                Op::VecFmaddS {
                    count: 4,
                    dst: 24,
                    a: 60,
                    s: 28,
                    c: 20,
                },
                24,
            ),
            (
                Op::VecBinS {
                    op: VecBinOp::Max,
                    count: 4,
                    dst: 60,
                    a: 20,
                    s: 28,
                },
                Op::VecBinS {
                    op: VecBinOp::Min,
                    count: 4,
                    dst: 40,
                    a: 60,
                    s: 32,
                },
                40,
            ),
            (
                Op::VecBinS {
                    op: VecBinOp::Max,
                    count: 4,
                    dst: 60,
                    a: 20,
                    s: 28,
                },
                Op::VecBinS {
                    op: VecBinOp::Min,
                    count: 4,
                    dst: 20,
                    a: 60,
                    s: 32,
                },
                20,
            ),
        ];
        for (first, second, dst) in cases {
            let fused = super::fuse_mix_pair(first, second, &reads)
                .unwrap_or_else(|| panic!("{first:?} + {second:?} fuses"));
            let mut pair = load.to_vec();
            pair.extend([first, second]);
            let mut single = load.to_vec();
            single.push(fused);
            // Compare the destination plus every input range, bit for bit.
            for (slot, src) in [(0u16, dst), (4, 20), (8, 24), (12, 28)] {
                pair.push(Op::VecStoreOutput {
                    src,
                    slot,
                    count: 4,
                });
                single.push(Op::VecStoreOutput {
                    src,
                    slot,
                    count: 4,
                });
            }
            assert_eq!(
                output_bits(pair, &inputs),
                output_bits(single, &inputs),
                "{fused:?} differs from its two-op lowering"
            );
        }
    }

    #[test]
    fn mix_fusion_skips_a_jump_into_the_pair() {
        let pair = vec![
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 2,
                dst: 40,
                a: 21,
                b: 20,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 30,
                a: 40,
                s: 22,
                c: 20,
            },
        ];
        assert_eq!(
            super::fuse_mix_clamp(&pair, 64, &mut super::Scratch::default())
                .expect("the pair fuses")
                .len(),
            1,
            "the pair fuses"
        );
        let mut jumped = pair.clone();
        jumped.push(Op::Jump { target: 1 });
        let kept = super::fuse_mix_clamp(&jumped, 64, &mut super::Scratch::default())
            .unwrap_or_else(|| jumped.clone());
        assert_eq!(
            kept.len(),
            3,
            "a jump target on the second op blocks fusion"
        );
        assert!(matches!(kept[0], Op::VecBin { .. }));
    }

    const FOG_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_world;
uniform float u_useFog;
uniform vec3 u_fogColor;
out vec4 fragColor;
void main(){
  vec3 color = vec3(0.25, 0.5, 0.75);
  if (u_useFog > 0.5) {
    float d = length(v_world);
    color = mix(color, u_fogColor, clamp(exp(-d), 0.0, 1.0));
  }
  fragColor = vec4(color, 1.0);
}
"#;

    fn fog_fragment() -> RawShader {
        crate::shader::glsl::compile_stage(FOG_FS, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("the fog fragment compiles")
    }

    fn fog_inputs() -> Vec<Lane16> {
        vec![
            lanes(|i| i as f32 * 0.25),
            lanes(|i| i as f32 * -0.5 + 1.0),
            lanes(|i| 2.0 + i as f32),
        ]
    }

    #[test]
    fn constant_uniform_branches_fold_away_and_stay_bit_exact() {
        let raw = fog_fragment();
        let uniform = |name: &str| {
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .expect(name)
                .offset
        };
        let (use_fog, fog_color) = (
            u32::from(uniform("u_useFog")),
            uniform("u_fogColor") as usize,
        );
        assert_eq!(
            super::branch_uniform_slots(&raw),
            [use_fog],
            "the `if` gate is the one slot"
        );
        assert!(
            super::branch_uniform_slots(&frag(Vec::new(), 0, Vec::new(), Vec::new())).is_empty()
        );

        let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        uniforms[fog_color..fog_color + 3].copy_from_slice(&[0.9, 0.2, 0.1]);
        let inputs = fog_inputs();
        let plain = optimize_and_verify(raw.clone()).expect("the unspecialized shader optimizes");

        let fog_off = super::specialize_uniforms(&raw, &[(use_fog, 0.0)]).expect("fog off");
        let fog_on = super::specialize_uniforms(&raw, &[(use_fog, 1.0)]).expect("fog on");
        // The branch, its mask and the `exp`/`mix` behind it are gone when fog is off.
        assert!(
            fog_off.op_count() * 2 < plain.op_count(),
            "{} vs {}",
            fog_off.op_count(),
            plain.op_count()
        );
        assert!(fog_off.ops.iter().all(|op| !matches!(
            op,
            Op::MaskPush { .. }
                | Op::Exp { .. }
                | Op::VecMixS { .. }
                | Op::VecUn {
                    op: VecUnOp::Exp,
                    ..
                }
        )));
        assert!(fog_on
            .ops
            .iter()
            .all(|op| !matches!(op, Op::MaskPush { .. })));
        for shader in [&fog_off, &fog_on] {
            assert!(shader
                .uniform_inits
                .iter()
                .all(|&(_, slot)| u32::from(slot) != use_fog));
        }

        for (value, specialized) in [(0.0f32, &fog_off), (1.0, &fog_on)] {
            uniforms[use_fog as usize] = value;
            let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
            let (got, got_alive) =
                run_fragment(specialized, &uniforms, &inputs, Lane16::all_ones());
            assert_eq!(bits(want_alive), bits(got_alive), "u_useFog={value} lanes");
            for slot in 0..MAX_MRT_OUTPUTS {
                for channel in 0..4 {
                    assert_eq!(
                        bits(want[slot][channel]),
                        bits(got[slot][channel]),
                        "u_useFog={value} slot {slot} channel {channel}"
                    );
                }
            }
        }
    }

    const GATED_SAMPLE_FS: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform float u_detail;
out vec4 fragColor;
void main(){
  vec4 color = vec4(v_uv, 0.0, 1.0);
  if (u_detail > 0.5) { color = texture(u_tex, v_uv); }
  fragColor = color;
}
"#;

    #[test]
    fn a_constant_gate_removes_a_dead_texture_fetch() {
        let raw = crate::shader::glsl::compile_stage(
            GATED_SAMPLE_FS,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("the gated sample fragment compiles");
        let slot = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| u.name == "u_detail")
            .expect("u_detail")
            .offset;
        let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
        assert!(
            plain.ops.iter().any(|op| matches!(op, Op::Sample2D { .. })),
            "{:?}",
            plain.ops
        );

        let off = super::specialize_uniforms(&raw, &[(u32::from(slot), 0.0)]).expect("gate off");
        assert!(
            off.ops.iter().all(|op| !matches!(op, Op::Sample2D { .. })),
            "a fetch no lane can reach is gone: {:?}",
            off.ops
        );
        let on = super::specialize_uniforms(&raw, &[(u32::from(slot), 1.0)]).expect("gate on");
        assert!(
            on.ops.iter().any(|op| matches!(op, Op::Sample2D { .. })),
            "the reachable fetch stays"
        );

        let inputs = vec![lanes(|i| i as f32 * 0.125), lanes(|i| i as f32 * 0.25)];
        let uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
        let (got, got_alive) = run_fragment(&off, &uniforms, &inputs, Lane16::all_ones());
        assert_eq!(bits(want_alive), bits(got_alive));
        for slot in 0..MAX_MRT_OUTPUTS {
            for channel in 0..4 {
                assert_eq!(bits(want[slot][channel]), bits(got[slot][channel]));
            }
        }
    }

    fn compiled_stage(src: &str, stage: ShaderStage) -> CompiledShader {
        let raw = crate::shader::glsl::compile_stage(src, stage, GlApi::WebGl2).expect("compiles");
        optimize_and_verify(raw).expect("optimizes")
    }

    #[test]
    fn real_site_shaders_leave_no_redundant_ops() {
        const MAPLIBRE_FS: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
uniform vec4 u_color;
uniform float u_opacity;
out vec4 fragColor;
void main() {
  fragColor = u_color * u_opacity;
}
"#;
        let raw =
            crate::shader::glsl::compile_stage(MAPLIBRE_FS, ShaderStage::Fragment, GlApi::WebGl2)
                .expect("maplibre fill compiles");
        let offset = |name: &str| {
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .unwrap_or_else(|| panic!("{name} uniform"))
                .offset as usize
        };
        let (color, opacity) = (offset("u_color"), offset("u_opacity"));
        let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        uniforms[color..color + 4].copy_from_slice(&[0.2, 0.4, 0.6, 1.0]);
        for value in [0.0f32, 0.5, 0.85, 1.0, -0.5, f32::NAN] {
            uniforms[opacity] = value;
            let optimized = differential(raw.clone(), &uniforms, &[], Lane16::all_ones(), None);
            assert!(
                matches!(
                    optimized.setup_ops.as_slice(),
                    [Op::VecBinS {
                        op: VecBinOp::Mul,
                        count: 4,
                        ..
                    }]
                ),
                "uniform multiply should pack into one vector setup op: {:?}",
                optimized.setup_ops
            );
            assert!(
                matches!(optimized.ops.as_slice(), [Op::ReturnVec4 { .. }]),
                "the body should only return the setup color: {:?}",
                optimized.ops
            );
            // `TrivialFragment` has no uniform-expression variant: `UniformColor` reads raw
            // `fs_uniforms` slots, so classifying this as a uniform color would ignore `u_opacity`.
            assert_eq!(optimized.reflection.trivial, None);
        }

        const BLOOM_BLUR_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uDir;
out vec4 fragColor;
void main() {
  vec3 sum = texture(uTex, vUv).rgb * 0.1346;
  sum += (texture(uTex, vUv + uDir * 1.0).rgb + texture(uTex, vUv - uDir * 1.0).rgb) * 0.1273;
  sum += (texture(uTex, vUv + uDir * 2.0).rgb + texture(uTex, vUv - uDir * 2.0).rgb) * 0.1078;
  sum += (texture(uTex, vUv + uDir * 3.0).rgb + texture(uTex, vUv - uDir * 3.0).rgb) * 0.0816;
  sum += (texture(uTex, vUv + uDir * 4.0).rgb + texture(uTex, vUv - uDir * 4.0).rgb) * 0.0553;
  sum += (texture(uTex, vUv + uDir * 5.0).rgb + texture(uTex, vUv - uDir * 5.0).rgb) * 0.0336;
  sum += (texture(uTex, vUv + uDir * 6.0).rgb + texture(uTex, vUv - uDir * 6.0).rgb) * 0.0182;
  sum += (texture(uTex, vUv + uDir * 7.0).rgb + texture(uTex, vUv - uDir * 7.0).rgb) * 0.0088;
  fragColor = vec4(sum, 1.0);
}
"#;
        let bloom = compiled_stage(BLOOM_BLUR_FS, ShaderStage::Fragment);
        assert!(
            bloom.ops.iter().all(|op| !matches!(
                op,
                Op::Mov { .. } | Op::VecMov { .. } | Op::MaskedMov { .. } | Op::VecMaskedMov { .. }
            )),
            "no copies should survive in the blur body: {:?}",
            bloom.ops
        );
        assert!(
            bloom
                .setup_ops
                .iter()
                .all(|op| !matches!(op, Op::Mul { .. })),
            "the tap-direction multiplies should pack into vector setup ops: {:?}",
            bloom.setup_ops
        );

        const SKIN_DEPTH_VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec2 vUv;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vUv = aPos.xy * 0.5 + 0.5;
  gl_Position = uLightViewProj * uModel * p;
}
"#;
        let depth = compiled_stage(SKIN_DEPTH_VS, ShaderStage::Vertex);
        assert_eq!(
            depth
                .ops
                .iter()
                .filter(|op| matches!(op, Op::Trunc { .. }))
                .count(),
            8,
            "each bone keeps only the mod/div truncations: {:?}",
            depth.ops
        );
        assert!(
            depth.setup_ops.iter().all(|op| matches!(
                op,
                Op::VecBinS { .. } | Op::VecFmaddS { .. } | Op::VecFmadd { .. }
            )),
            "the hoisted matrix product should vectorize: {:?}",
            depth.setup_ops
        );

        const SKIN_CHAR_VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vNormal;
out vec3 vWorld;
out vec4 vShadowCoord;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vec4 n = b0 * vec4(aNormal, 0.0) * aWeights.x
         + b1 * vec4(aNormal, 0.0) * aWeights.y
         + b2 * vec4(aNormal, 0.0) * aWeights.z
         + b3 * vec4(aNormal, 0.0) * aWeights.w;
  vec4 world = uModel * p;
  vNormal = (uModel * vec4(n.xyz, 0.0)).xyz;
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}
"#;
        let character = compiled_stage(SKIN_CHAR_VS, ShaderStage::Vertex);
        assert_eq!(
            character
                .ops
                .iter()
                .filter(|op| matches!(op, Op::Trunc { .. }))
                .count(),
            8,
            "each bone keeps only the mod/div truncations: {:?}",
            character.ops
        );

        const OCEAN_SKY_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(vColor, 1.0);
}
"#;
        let sky = compiled_stage(OCEAN_SKY_FS, ShaderStage::Fragment);
        assert_eq!(
            sky.reflection.trivial, None,
            "vec3 varying plus constant alpha"
        );

        const OCEAN_WATER_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vView;
uniform vec3 uSunDir;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = vView;
  float ndv = max(dot(N, V), 0.0);
  float f = 1.0 - ndv;
  float fresnel = 0.02 + 0.98 * f * f * f * f * f;
  vec3 R = reflect(-V, N);
  float sunDot = max(dot(R, uSunDir), 0.0);
  vec3 skyRefl = mix(
    vec3(0.06, 0.14, 0.30),
    vec3(0.52, 0.70, 0.95),
    clamp(R.y * 0.5 + 0.5, 0.0, 1.0)
  );
  skyRefl += vec3(1.0, 0.85, 0.65) * sunDot * sunDot * sunDot * sunDot;
  vec3 col = mix(vec3(0.01, 0.05, 0.09), skyRefl * 1.4, fresnel);
  vec3 H = normalize(uSunDir + V);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  col += vec3(1.0, 0.9, 0.75) * sp * 2.0;
  fragColor = vec4(col, 1.0);
}
"#;
        let raw = crate::shader::glsl::compile_stage(
            OCEAN_WATER_FS,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("ocean water compiles");
        let sun = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| u.name == "uSunDir")
            .expect("uSunDir")
            .offset as usize;
        let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        uniforms[sun..sun + 3].copy_from_slice(&[0.4, 0.8, 0.2]);
        let inputs: Vec<Lane16> = (0..6)
            .map(|s| lanes(|i| i as f32 * 0.01 + s as f32 * 0.1))
            .collect();
        // `fuse_mix_clamp` lowers `mix` to `a + (b - a) * t` (and FMA fusion rounds once), so
        // compare with the same ULP tolerance the other fused shaders use.
        let water = differential(raw, &uniforms, &inputs, Lane16::all_ones(), Some(1e-5));
        assert!(
            water.ops.iter().all(|op| !matches!(
                op,
                Op::Mov { .. } | Op::VecMov { .. } | Op::MaskedMov { .. } | Op::VecMaskedMov { .. }
            )),
            "no copies should survive in the water body: {:?}",
            water.ops
        );

        const OCEAN_WATER_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform vec3 uEye;
uniform float uTime;
out vec3 vNormal;
out vec3 vView;
float waveHeight(vec2 p) {
  float h = 0.22 * sin(p.x * 0.8 + uTime * 0.7);
  h += 0.14 * sin(p.y * 1.1 - uTime * 0.5 + p.x * 0.3);
  h += 0.08 * sin((p.x + p.y) * 1.9 + uTime * 1.1);
  h += 0.04 * cos(p.x * 2.7 - p.y * 2.1 + uTime * 0.9);
  return h;
}
void main() {
  vec2 xz = vec2(aPos.x * 12.0, aPos.y * 14.0 - 8.0);
  float h = waveHeight(xz);
  float e = 0.05;
  float hx = waveHeight(xz + vec2(e, 0.0));
  float hz = waveHeight(xz + vec2(0.0, e));
  vNormal = normalize(vec3(-(hx - h) / e, 1.0, -(hz - h) / e));
  vec3 world = vec3(xz.x, h, xz.y);
  vView = normalize(uEye - world);
  gl_Position = uViewProj * vec4(world, 1.0);
}
"#;
        let water_vs = compiled_stage(OCEAN_WATER_VS, ShaderStage::Vertex);
        assert!(water_vs.num_regs < 64, "{} registers", water_vs.num_regs);
    }

    #[test]
    fn specializing_no_uniform_matches_the_plain_optimizer() {
        let raw = fog_fragment();
        let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
        let untouched = super::specialize_uniforms(&raw, &[]).expect("nothing to specialize");
        assert_eq!(untouched.op_count(), plain.op_count());
        let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
        let inputs = fog_inputs();
        for value in [0.0f32, 1.0] {
            let use_fog = raw
                .reflection
                .uniforms
                .iter()
                .find(|u| u.name == "u_useFog")
                .expect("u_useFog")
                .offset;
            uniforms[use_fog as usize] = value;
            let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
            let (got, got_alive) = run_fragment(&untouched, &uniforms, &inputs, Lane16::all_ones());
            assert_eq!(bits(want_alive), bits(got_alive));
            for slot in 0..MAX_MRT_OUTPUTS {
                for channel in 0..4 {
                    assert_eq!(bits(want[slot][channel]), bits(got[slot][channel]));
                }
            }
        }
    }

    const UBO_PRELUDE: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  mat4 u_projection_fallback_matrix;
  vec4 u_projection_tile_mercator_coords;
  vec4 u_projection_clipping_plane;
  vec4 u_projection_tile_origin;
  vec2 u_projection_tile_origin_position;
  float u_projection_transition;
  int u_projection_clip_antimeridian;
};
layout(std140) uniform FrameUBO {
  vec2 u_units_to_pixels;
  vec2 u_world_size;
  float u_camera_to_center_distance;
  float u_symbol_fade_change;
  float u_aspect_ratio;
  float u_device_pixel_ratio;
  vec2 u_viewport_size;
  vec2 u_pixel_extrude_scale;
  float u_pitch;
};
"#;

    #[test]
    fn uniform_only_fragment_shaders_with_unused_ubos_classify() {
        let source = format!(
            "{UBO_PRELUDE}uniform vec4 u_color;\nuniform float u_opacity;\nout vec4 fragColor;\nvoid main() {{ fragColor = u_color; }}\n"
        );
        let raw = crate::shader::glsl::compile_stage(&source, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("uniform copy compiles");
        let slot = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| u.name == "u_color")
            .expect("u_color")
            .offset;
        assert!(
            slot >= 64,
            "u_color should sit past the six-bit field, got {slot}"
        );
        let optimized = differential(raw.clone(), &[], &[], Lane16::all_ones(), None);
        assert_eq!(
            optimized.reflection.trivial,
            Some(TrivialFragment::UniformColor {
                uniform_offset: slot
            })
        );

        // A literal identity multiply folds away, leaving the uniform copy to classify.
        let identity = source.replace("fragColor = u_color;", "fragColor = u_color * 1.0;");
        let raw =
            crate::shader::glsl::compile_stage(&identity, ShaderStage::Fragment, GlApi::WebGl2)
                .expect("identity multiply compiles");
        let optimized = optimize_and_verify(raw).expect("identity optimizes");
        assert_eq!(
            optimized.reflection.trivial,
            Some(TrivialFragment::UniformColor {
                uniform_offset: slot
            })
        );

        // A uniform expression is not a raw uniform copy: `UniformColor` would ignore opacity.
        let multiply = source.replace("fragColor = u_color;", "fragColor = u_color * u_opacity;");
        let raw =
            crate::shader::glsl::compile_stage(&multiply, ShaderStage::Fragment, GlApi::WebGl2)
                .expect("uniform multiply compiles");
        let optimized = optimize_and_verify(raw).expect("uniform multiply optimizes");
        assert_eq!(optimized.reflection.trivial, None);

        // Varying and sampler inputs stay on their own patterns, never a uniform color.
        let varying = format!(
            "{UBO_PRELUDE}uniform vec4 u_color;\nin vec4 v_tint;\nout vec4 fragColor;\nvoid main() {{ fragColor = u_color * v_tint; }}\n"
        );
        let raw =
            crate::shader::glsl::compile_stage(&varying, ShaderStage::Fragment, GlApi::WebGl2)
                .expect("varying multiply compiles");
        let optimized = optimize_and_verify(raw).expect("varying multiply optimizes");
        assert_eq!(optimized.reflection.trivial, None);

        let sampled = format!(
            "{UBO_PRELUDE}uniform vec4 u_color;\nuniform sampler2D u_tex;\nin vec2 v_uv;\nout vec4 fragColor;\nvoid main() {{ fragColor = texture(u_tex, v_uv) * u_color; }}\n"
        );
        let raw =
            crate::shader::glsl::compile_stage(&sampled, ShaderStage::Fragment, GlApi::WebGl2)
                .expect("tinted sample compiles");
        let optimized = optimize_and_verify(raw).expect("tinted sample optimizes");
        assert_eq!(optimized.reflection.trivial, None);
    }

    #[test]
    fn maplibre_fill_packs_its_uniform_multiply_and_stays_a_micro_tape() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
uniform mat4 u_matrix;
void main() { gl_Position = u_matrix * vec4(aPos, 0.0, 1.0); }
"#;
        const FS: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
uniform vec4 u_color;
uniform float u_opacity;
out vec4 fragColor;
void main() { fragColor = u_color * u_opacity; }
"#;
        let prog = crate::shader::compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
        assert!(matches!(
            prog.fs.setup_ops.as_slice(),
            [Op::VecBinS {
                op: VecBinOp::Mul,
                count: 4,
                ..
            }]
        ));
        assert!(matches!(prog.fs.ops.as_slice(), [Op::ReturnVec4 { .. }]));
        assert!(
            matches!(
                crate::raster::recognize_fast_kernel(&prog, true, true),
                Some(crate::raster::NativeFragKernel::Micro(_))
            ),
            "vectorized setup ops must keep the fill on the micro-tape path"
        );
    }

    #[test]
    fn setup_vectorization_skips_forms_the_tape_cannot_encode() {
        const FS: &str = r#"#version 300 es
precision highp float;
uniform vec4 u_a;
uniform vec4 u_b;
out vec4 fragColor;
void main() { fragColor = min(u_a, u_b); }
"#;
        let raw = crate::shader::glsl::compile_stage(FS, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("min compiles");
        let optimized = optimize_and_verify(raw).expect("min optimizes");
        assert_eq!(optimized.setup_ops.len(), 4, "{:?}", optimized.setup_ops);
        assert!(
            optimized
                .setup_ops
                .iter()
                .all(|op| matches!(op, Op::Min { .. })),
            "a vector min has no tape encoding and must stay scalar: {:?}",
            optimized.setup_ops
        );
    }

    #[test]
    fn rounding_an_integral_result_folds_bit_exactly() {
        let mut body = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Floor { dst: 1, src: 0 },
            Op::Trunc { dst: 2, src: 1 },
            Op::Ceil { dst: 3, src: 2 },
            Op::Mov { dst: 4, src: 3 },
            Op::Mov { dst: 5, src: 3 },
            Op::Mov { dst: 6, src: 3 },
            Op::Mov { dst: 7, src: 3 },
        ];
        body.extend(stores(4));
        let patterns: [u32; 16] = [
            0x7fc0_0000,
            0x7f80_0001,
            0xffc0_0001,
            0x8000_0000,
            0,
            0x3f00_0000,
            0xbf00_0000,
            0x7f80_0000,
            0xff80_0000,
            0x3fc0_0000,
            0xbfc0_0000,
            0x4b00_0000,
            0xcb00_0000,
            0x0000_0001,
            0x3e80_0000,
            0xbe80_0000,
        ];
        let input = Lane16::from_array(core::array::from_fn(|i| f32::from_bits(patterns[i])));
        let optimized = differential(
            frag(body, 8, Vec::new(), Vec::new()),
            &[],
            &[input],
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized
                .ops
                .iter()
                .all(|op| !matches!(op, Op::Trunc { .. } | Op::Ceil { .. })),
            "rounding an integral result should fold: {:?}",
            optimized.ops
        );

        // Negative control: truncating a raw input is not integral and must remain.
        let mut body = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Trunc { dst: 1, src: 0 },
            Op::Mov { dst: 2, src: 1 },
            Op::Mov { dst: 3, src: 1 },
            Op::Mov { dst: 4, src: 1 },
            Op::Mov { dst: 5, src: 1 },
        ];
        body.extend(stores(2));
        let optimized = differential(
            frag(body, 6, Vec::new(), Vec::new()),
            &[],
            &[input],
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Trunc { .. })),
            "truncating a non-integral input must stay: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn dead_write_sweep_drops_unread_writes_and_keeps_the_rest() {
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Add { dst: 1, a: 0, b: 6 },
            Op::StoreOutput { slot: 0, src: 1 },
            Op::Mul { dst: 2, a: 1, b: 6 },
            Op::StoreOutput { slot: 1, src: 2 },
            Op::Mov { dst: 1, src: 2 },
        ];
        let out = super::eliminate_dead_writes(ops, 8);
        assert_eq!(out.len(), 5, "the trailing dead copy should go: {out:?}");
        assert!(out.iter().all(|op| !matches!(op, Op::Mov { dst: 1, .. })));

        // A transitive dead chain drops every op whose result nothing reads.
        let chain = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mul { dst: 1, a: 0, b: 2 },
            Op::Add { dst: 3, a: 1, b: 2 },
            Op::StoreOutput { slot: 0, src: 0 },
        ];
        assert_eq!(super::eliminate_dead_writes(chain, 8).len(), 2);

        // Control flow keeps the conservative global sweep.
        let branched = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::MaskPush { cond: 0, skip: 2 },
            Op::Mov { dst: 1, src: 0 },
            Op::MaskPop,
        ];
        assert_eq!(super::eliminate_dead_writes(branched.clone(), 8), branched);

        // Masked writes preserve inactive lanes, and roots (stores, discard) stay.
        let masked = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 0 },
            Op::MaskedMov { dst: 2, src: 1 },
        ];
        assert_eq!(super::eliminate_dead_writes(masked.clone(), 8), masked);
        let stored = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::StoreOutput { slot: 0, src: 1 },
        ];
        assert_eq!(
            super::eliminate_dead_writes(stored, 8),
            vec![Op::StoreOutput { slot: 0, src: 1 }]
        );
        let discarding = vec![Op::LoadInput { dst: 0, slot: 0 }, Op::Discard];
        assert_eq!(
            super::eliminate_dead_writes(discarding, 8),
            vec![Op::Discard]
        );
    }

    #[test]
    fn dead_write_sweep_matches_the_raw_shader() {
        let mut body = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Add { dst: 1, a: 0, b: 5 },
            Op::Mov { dst: 2, src: 1 },
            Op::Mov { dst: 3, src: 1 },
            Op::Mov { dst: 4, src: 1 },
            Op::Mov { dst: 5, src: 1 },
            Op::Mov { dst: 6, src: 1 },
            Op::Mov { dst: 2, src: 0 },
        ];
        body.extend(stores(3));
        let optimized = differential(
            frag(body, 8, vec![(5, 0.5)], Vec::new()),
            &[],
            &varyings(),
            Lane16::all_ones(),
            None,
        );
        assert!(
            optimized.ops.len() <= 7
                && !optimized.ops.iter().any(|op| matches!(op, Op::Mov { .. })),
            "the dead write into the reused register should go: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn classify_trivial_reads_load_const_and_packed_transfers() {
        let mut shader = compiled_shader(
            vec![
                Op::UniformSpan { len: 4 },
                Op::LoadConst { dst: 0, idx: 0 },
                Op::LoadConst { dst: 1, idx: 1 },
                Op::LoadConst { dst: 2, idx: 2 },
                Op::LoadConst { dst: 3, idx: 3 },
                Op::ReturnVec4 { src: 0 },
            ],
            4,
            Vec::new(),
        );
        shader.const_pool = vec![
            0.25f32.to_bits(),
            0.5f32.to_bits(),
            0.75f32.to_bits(),
            1.0f32.to_bits(),
        ];
        super::classify_trivial(&mut shader);
        assert_eq!(
            shader.reflection.trivial,
            Some(TrivialFragment::ConstantColor([
                0.25f32.to_bits(),
                0.5f32.to_bits(),
                0.75f32.to_bits(),
                1.0f32.to_bits(),
            ]))
        );

        let mut shader = compiled_shader(
            vec![
                Op::VecLoadInput {
                    dst: 0,
                    slot: 8,
                    count: 4,
                },
                Op::VecStoreOutput {
                    src: 0,
                    slot: 0,
                    count: 4,
                },
            ],
            4,
            Vec::new(),
        );
        super::classify_trivial(&mut shader);
        assert_eq!(
            shader.reflection.trivial,
            Some(TrivialFragment::VaryingColor { varying_slot: 8 })
        );
    }

    #[test]
    fn fuses_non_constant_smoothstep_edges_and_matches_vm() {
        let source = "precision highp float;
            varying float x;
            uniform float u0;
            uniform float u1;
            void main() {
                gl_FragColor = vec4(smoothstep(u0, u1, x), 0.0, 0.0, 1.0);
            }";
        let (raw, shader) = compile_frag(source);
        assert!(!raw.ops.iter().any(|op| matches!(op, Op::Smoothstep { .. })));
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::Smoothstep { .. })),
            "smoothstep chain should fuse: {:?}",
            shader.ops
        );
        let inputs = vec![lanes(|i| i as f32 * 0.125 - 0.5)];
        differential(raw, &[0.1, 0.9], &inputs, Lane16::all_ones(), Some(1e-6));
    }

    #[test]
    fn smoothstep_fusion_rejects_changed_bounds_and_live_temps() {
        let consts = vec![(4, 0.0), (5, 1.0), (6, 2.0), (7, 3.0)];
        let base = vec![
            Op::Sub {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Mul {
                dst: 11,
                a: 10,
                b: 3,
            },
            Op::Clamp {
                dst: 12,
                x: 11,
                lo: 4,
                hi: 5,
            },
            Op::Mul {
                dst: 13,
                a: 12,
                b: 12,
            },
            Op::Mul {
                dst: 14,
                a: 6,
                b: 12,
            },
            Op::Sub {
                dst: 15,
                a: 7,
                b: 14,
            },
            Op::Mul {
                dst: 16,
                a: 13,
                b: 15,
            },
            Op::ReturnVec4 { src: 16 },
        ];
        let mut fused = compiled_shader(base.clone(), 20, consts.clone());
        super::fuse_smoothstep(&mut fused, &mut super::Scratch::default());
        assert!(fused
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. })));

        // Negative controls: wrong clamp bound, and an intermediate read after the chain.
        let mut wrong_bounds = compiled_shader(
            base.clone(),
            20,
            vec![(4, 0.0), (5, 2.0), (6, 2.0), (7, 3.0)],
        );
        super::fuse_smoothstep(&mut wrong_bounds, &mut super::Scratch::default());
        assert!(!wrong_bounds
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. })));

        let mut live = base;
        live.insert(7, Op::Mov { dst: 20, src: 13 });
        let mut live = compiled_shader(live, 24, consts);
        super::fuse_smoothstep(&mut live, &mut super::Scratch::default());
        assert!(!live
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. })));
    }

    #[test]
    fn folds_broadcast_vec_bin_and_rejects_live_lanes() {
        let mut shader = compiled_shader(
            vec![
                Op::Sub { dst: 5, a: 1, b: 2 },
                Op::Mov { dst: 6, src: 5 },
                Op::Mov { dst: 7, src: 5 },
                Op::VecBin {
                    op: VecBinOp::Mul,
                    count: 3,
                    dst: 8,
                    a: 1,
                    b: 5,
                },
                Op::VecMov {
                    count: 2,
                    dst: 6,
                    src: 8,
                },
                Op::ReturnVec4 { src: 8 },
            ],
            16,
            vec![(2, 1.0)],
        );
        super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
        assert!(shader.ops.iter().any(|op| matches!(
            op,
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 3,
                dst: 8,
                a: 1,
                s: 5
            }
        )));
        assert!(!shader.ops.iter().any(|op| matches!(op, Op::Mov { .. })));

        // Negative control: a lane read after the vector op keeps the splat moves.
        let mut live = compiled_shader(
            vec![
                Op::Sub { dst: 5, a: 1, b: 2 },
                Op::Mov { dst: 6, src: 5 },
                Op::Mov { dst: 7, src: 5 },
                Op::VecBin {
                    op: VecBinOp::Mul,
                    count: 3,
                    dst: 8,
                    a: 1,
                    b: 5,
                },
                Op::Mov { dst: 9, src: 6 },
                Op::ReturnVec4 { src: 9 },
            ],
            16,
            vec![(2, 1.0)],
        );
        super::fold_broadcast_vec_bins(&mut live, &mut super::Scratch::default());
        assert!(!live.ops.iter().any(|op| matches!(op, Op::VecBinS { .. })));
        assert_eq!(
            live.ops
                .iter()
                .filter(|op| matches!(op, Op::Mov { .. }))
                .count(),
            3
        );
    }

    #[test]
    fn broadcast_vec_bin_matches_vm() {
        let mut body = vec![
            Op::Sub {
                dst: 10,
                a: 7,
                b: 1,
            },
            Op::Mov { dst: 11, src: 10 },
            Op::Mov { dst: 12, src: 10 },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 3,
                dst: 13,
                a: 1,
                b: 10,
            },
            Op::Mov { dst: 16, src: 7 },
        ];
        body.extend(stores(13));
        let raw = frag(with_prologue(body), 24, vec![(7, 1.0)], Vec::new());
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
        assert!(
            optimized.ops.iter().any(|op| matches!(
                op,
                Op::VecBinS {
                    op: VecBinOp::Mul,
                    ..
                }
            )),
            "broadcast vector multiply should fold: {:?}",
            optimized.ops
        );
    }

    #[test]
    fn clamp_fusion_reuses_a_shared_temp_that_dies_after_the_pair() {
        let ops = vec![
            Op::Mov { dst: 9, src: 10 },
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 10,
                a: 2,
                s: 3,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 12,
                a: 10,
                s: 4,
            },
            Op::Mov { dst: 10, src: 5 },
            Op::Mov { dst: 11, src: 5 },
            Op::ReturnVec4 { src: 12 },
        ];
        let out = super::fuse_mix_clamp(&ops, 16, &mut super::Scratch::default())
            .expect("the temp dies after the pair");
        assert!(out.iter().any(|op| matches!(
            op,
            Op::VecClampS {
                dst: 12,
                src: 2,
                lo: 3,
                hi: 4,
                count: 2
            }
        )));

        // Negative control: a read of the temp lane after the pair keeps both ops.
        let live = vec![
            Op::Mov { dst: 9, src: 10 },
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 10,
                a: 2,
                s: 3,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 12,
                a: 10,
                s: 4,
            },
            Op::Mov { dst: 20, src: 10 },
            Op::ReturnVec4 { src: 12 },
        ];
        assert!(super::fuse_mix_clamp(&live, 16, &mut super::Scratch::default()).is_none());
    }

    fn ungated_smoothstep_scan(ops: &[Op]) -> bool {
        let scalar = ops.windows(7).any(|w| {
            matches!(
                (&w[0], &w[1], &w[2], &w[3], &w[4], &w[5], &w[6]),
                (
                    Op::Sub { .. },
                    Op::Mul { .. },
                    Op::Clamp { .. },
                    Op::Mul { .. },
                    Op::Mul { .. },
                    Op::Sub { .. },
                    Op::Mul { .. }
                )
            )
        });
        let vector = ops.windows(6).any(|w| {
            matches!(
                (&w[0], &w[1], &w[2], &w[3], &w[4], &w[5]),
                (
                    Op::Sub { .. },
                    Op::Mul { .. },
                    Op::Clamp { .. },
                    Op::VecBinS {
                        op: VecBinOp::Mul,
                        count: 2,
                        ..
                    },
                    Op::Sub { .. },
                    Op::Mul { .. }
                )
            )
        });
        scalar || vector
    }

    #[test]
    fn fast_gates_match_ungated_scans_and_leave_non_candidates_untouched() {
        let prefix = || {
            vec![
                Op::Sub {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                Op::Mul {
                    dst: 11,
                    a: 10,
                    b: 3,
                },
                Op::Clamp {
                    dst: 12,
                    x: 11,
                    lo: 4,
                    hi: 5,
                },
            ]
        };
        let scalar = {
            let mut ops = prefix();
            ops.extend([
                Op::Mul {
                    dst: 13,
                    a: 12,
                    b: 12,
                },
                Op::Mul {
                    dst: 14,
                    a: 6,
                    b: 12,
                },
                Op::Sub {
                    dst: 15,
                    a: 7,
                    b: 14,
                },
                Op::Mul {
                    dst: 16,
                    a: 13,
                    b: 15,
                },
            ]);
            ops
        };
        let vector = {
            let mut ops = prefix();
            ops.extend([
                Op::VecBinS {
                    op: VecBinOp::Mul,
                    count: 2,
                    dst: 13,
                    a: 12,
                    s: 12,
                },
                Op::Sub {
                    dst: 15,
                    a: 7,
                    b: 14,
                },
                Op::Mul {
                    dst: 16,
                    a: 13,
                    b: 15,
                },
            ]);
            ops
        };
        let mut near = prefix();
        near.extend([
            Op::Mul {
                dst: 13,
                a: 12,
                b: 12,
            },
            Op::Mul {
                dst: 14,
                a: 6,
                b: 12,
            },
            Op::Sub {
                dst: 15,
                a: 7,
                b: 14,
            },
            Op::Mov { dst: 16, src: 13 },
        ]);
        let no_clamp = vec![
            Op::Sub {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Mul {
                dst: 11,
                a: 10,
                b: 3,
            },
            Op::Min {
                dst: 12,
                a: 11,
                b: 4,
            },
            Op::Mul {
                dst: 13,
                a: 12,
                b: 12,
            },
            Op::Mul {
                dst: 14,
                a: 6,
                b: 12,
            },
            Op::Sub {
                dst: 15,
                a: 7,
                b: 14,
            },
            Op::Mul {
                dst: 16,
                a: 13,
                b: 15,
            },
        ];
        for ops in [&scalar, &vector, &near, &no_clamp] {
            assert_eq!(
                super::has_smoothstep_candidate(ops),
                ungated_smoothstep_scan(ops),
                "{ops:?}"
            );
        }
        assert!(super::has_smoothstep_candidate(&scalar));
        assert!(super::has_smoothstep_candidate(&vector));
        assert!(!super::has_smoothstep_candidate(&near));

        // A near-miss with a `Clamp` takes the fast skip and keeps the stream identical.
        let mut shader = compiled_shader(near, 20, vec![(4, 0.0), (5, 1.0)]);
        let before = shader.ops.clone();
        super::fuse_smoothstep(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.ops, before);
    }

    #[test]
    fn fast_gates_skip_mix_clamp_and_broadcast_non_candidates() {
        // `VecBinS` exists, but no adjacent Max/Min pair shares the temp.
        let ops = vec![
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 10,
                a: 2,
                s: 3,
            },
            Op::Mov { dst: 11, src: 10 },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 12,
                a: 10,
                s: 4,
            },
            Op::ReturnVec4 { src: 12 },
        ];
        assert!(super::fuse_mix_clamp(&ops, 16, &mut super::Scratch::default()).is_none());

        // A splat `Mov` not feeding a matching `VecBin` keeps the stream untouched.
        let ops = vec![
            Op::Mov { dst: 6, src: 5 },
            Op::Mov { dst: 7, src: 5 },
            Op::Sub { dst: 8, a: 1, b: 2 },
            Op::ReturnVec4 { src: 8 },
        ];
        let mut shader = compiled_shader(ops.clone(), 16, Vec::new());
        super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.ops, ops);

        // A splat chain with the wrong `VecBin` lane count also skips without edits.
        let ops = vec![
            Op::Mov { dst: 6, src: 5 },
            Op::Mov { dst: 7, src: 5 },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 2,
                dst: 8,
                a: 1,
                b: 5,
            },
            Op::ReturnVec4 { src: 8 },
        ];
        let mut shader = compiled_shader(ops.clone(), 16, Vec::new());
        super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
        assert_eq!(shader.ops, ops);
    }

    #[test]
    fn folds_abs_of_a_non_negative_bit_mask_and_keeps_signed_masks() {
        let out = fold_ops(
            vec![
                Op::BitBin {
                    op: BitOp::And,
                    dst: 10,
                    a: 1,
                    b: 5,
                },
                Op::Abs { dst: 11, src: 10 },
            ],
            vec![(5, 255.0)],
        );
        assert_eq!(out[1], Op::Mov { dst: 11, src: 10 });

        let out = fold_ops(
            vec![
                Op::BitBin {
                    op: BitOp::And,
                    dst: 10,
                    a: 1,
                    b: 5,
                },
                Op::Abs { dst: 11, src: 10 },
            ],
            vec![(5, 2_147_483_648.0)],
        );
        assert!(matches!(out[1], Op::Abs { dst: 11, src: 10 }), "{out:?}");
    }

    #[test]
    fn clamp_fusion_proves_temp_dead_across_control_flow() {
        let reads = vec![2u32; 64];
        let ops = vec![
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 60,
                a: 20,
                s: 22,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 30,
                a: 60,
                s: 23,
            },
            Op::MaskElse { skip: 4 },
            Op::Add {
                dst: 70,
                a: 1,
                b: 2,
            },
            Op::Add {
                dst: 71,
                a: 1,
                b: 2,
            },
        ];
        let out = super::fuse_mix_clamp(&ops, 64, &mut super::Scratch::default())
            .expect("the temp is dead after the branch");
        assert!(
            matches!(
                out[0],
                Op::VecClampS {
                    dst: 30,
                    src: 20,
                    lo: 22,
                    hi: 23,
                    count: 2
                }
            ),
            "{out:?}"
        );

        // A read of the temp after the branch keeps the pair scalar.
        let mut live = ops.clone();
        live[3] = Op::Add {
            dst: 70,
            a: 60,
            b: 1,
        };
        assert!(
            super::fuse_mix_clamp(&live, 64, &mut super::Scratch::default()).is_none(),
            "a later read must block fusion"
        );
    }

    #[test]
    fn clamp_fusion_allows_a_lower_destination_overlap() {
        let reads = vec![1u32; 64];
        let pair = vec![
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 60,
                a: 56,
                s: 22,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 55,
                a: 60,
                s: 23,
            },
        ];
        let out = super::fuse_mix_clamp(&pair, 64, &mut super::Scratch::default())
            .expect("dst below src reads before it writes");
        assert!(
            matches!(
                out.as_slice(),
                [Op::VecClampS {
                    dst: 55,
                    src: 56,
                    lo: 22,
                    hi: 23,
                    count: 2
                }]
            ),
            "{out:?}"
        );

        // A higher destination would overwrite an unread source lane.
        let clobber = vec![
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 2,
                dst: 60,
                a: 56,
                s: 22,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 2,
                dst: 57,
                a: 60,
                s: 23,
            },
        ];
        assert_eq!(super::fuse_mix_pair(clobber[0], clobber[1], &reads), None);
    }

    #[test]
    fn scalar_mul_sub_fuses_with_negated_invariants() {
        let raw = frag(
            with_prologue({
                let mut body = vec![
                    Op::Mul { dst: 5, a: 1, b: 6 },
                    Op::Sub { dst: 7, a: 8, b: 5 },
                    Op::Mov { dst: 20, src: 7 },
                    Op::Mov { dst: 21, src: 7 },
                    Op::Mov { dst: 22, src: 7 },
                    Op::Mov { dst: 23, src: 7 },
                ];
                body.extend(stores(20));
                body
            }),
            24,
            vec![(6, 2.0), (8, 1.0)],
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-6));
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::MulAdd { .. })),
            "{:?}",
            optimized.ops
        );

        // A setup output is negated once in setup and fused into the body.
        let mut shader = compiled_shader(
            vec![
                Op::Mul { dst: 5, a: 9, b: 1 },
                Op::Sub { dst: 7, a: 8, b: 5 },
            ],
            32,
            vec![(8, 1.0), (6, 3.0)],
        );
        shader.setup_ops.push(Op::Mov { dst: 9, src: 6 });
        super::fuse_scalar_fmsub_sites(&mut shader);
        assert!(
            shader
                .setup_ops
                .iter()
                .any(|op| matches!(op, Op::Neg { src: 9, .. })),
            "{:?}",
            shader.setup_ops
        );
        assert!(
            matches!(shader.ops.as_slice(), [Op::MulAdd { dst: 7, .. }]),
            "{:?}",
            shader.ops
        );

        // Both factors varying: nothing can be negated at draw level.
        let mut varying = compiled_shader(
            vec![
                Op::Mul { dst: 5, a: 1, b: 2 },
                Op::Sub { dst: 7, a: 8, b: 5 },
            ],
            32,
            vec![(8, 1.0)],
        );
        let before = varying.ops.clone();
        super::fuse_scalar_fmsub_sites(&mut varying);
        assert_eq!(varying.ops, before);

        // A live product after the subtract keeps the pair.
        let mut live = compiled_shader(
            vec![
                Op::Mul { dst: 5, a: 1, b: 6 },
                Op::Sub { dst: 7, a: 8, b: 5 },
                Op::Add { dst: 9, a: 5, b: 8 },
            ],
            32,
            vec![(6, 2.0), (8, 1.0)],
        );
        let before = live.ops.clone();
        super::fuse_scalar_fmsub_sites(&mut live);
        assert_eq!(live.ops, before);
    }

    #[test]
    fn smoothstep_tail_stays_intact_under_scalar_fmsub() {
        let fs = "precision highp float;
            varying float x;
            void main() {
                gl_FragColor = vec4(smoothstep(0.1, 0.9, x), 0.0, 0.0, 1.0);
            }";
        let (raw, optimized) = compile_frag(fs);
        assert!(
            optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::Smoothstep { .. })),
            "{:?}",
            optimized.ops
        );
        differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-5));
    }

    #[test]
    fn dot3_add_chain_fuses_and_matches_vm() {
        let first = Op::MulAdd {
            dst: 10,
            a: 1,
            b: 1,
            c: 4,
        };
        let second = Op::MulAdd {
            dst: 11,
            a: 2,
            b: 2,
            c: 10,
        };
        let third = Op::MulAdd {
            dst: 12,
            a: 3,
            b: 3,
            c: 11,
        };
        let use_count = super::count_reads(&[first, second, third], 32);
        let [dot, add] =
            super::try_fuse_dot3_add(first, second, third, &use_count).expect("contiguous chain");
        assert!(matches!(
            dot,
            Op::Dot3 {
                dst: 12,
                a: 1,
                b: 1
            }
        ));
        assert!(matches!(
            add,
            Op::Add {
                dst: 12,
                a: 12,
                b: 4
            }
        ));

        let shared = [first, second, third, Op::Mov { dst: 30, src: 10 }];
        let shared_count = super::count_reads(&shared, 32);
        assert!(super::try_fuse_dot3_add(shared[0], shared[1], shared[2], &shared_count).is_none());

        let gapped = Op::MulAdd {
            dst: 11,
            a: 4,
            b: 4,
            c: 10,
        };
        assert!(super::try_fuse_dot3_add(first, gapped, third, &use_count).is_none());

        let aliased = Op::MulAdd {
            dst: 4,
            a: 3,
            b: 3,
            c: 11,
        };
        assert!(super::try_fuse_dot3_add(first, second, aliased, &use_count).is_none());

        let raw = frag(
            with_prologue({
                let mut body = vec![
                    first,
                    second,
                    third,
                    Op::Mov { dst: 20, src: 12 },
                    Op::Mov { dst: 21, src: 12 },
                    Op::Mov { dst: 22, src: 12 },
                    Op::Mov { dst: 23, src: 12 },
                ];
                body.extend(stores(20));
                body
            }),
            24,
            Vec::new(),
            Vec::new(),
        );
        let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-6));
        assert!(
            optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
            "{:?}",
            optimized.ops
        );
    }

    #[test]
    fn vectorizes_mul_add_with_two_ranges_and_shared_addend() {
        let run = vec![
            Op::MulAdd {
                dst: 10,
                a: 1,
                b: 5,
                c: 9,
            },
            Op::MulAdd {
                dst: 11,
                a: 2,
                b: 6,
                c: 9,
            },
            Op::MulAdd {
                dst: 12,
                a: 3,
                b: 7,
                c: 9,
            },
        ];
        let out = super::vectorize_shared_mul_add(&run, 3, 3).expect("two ranges pack");
        assert!(
            matches!(
                out[0],
                Op::VecBin {
                    op: VecBinOp::Mul,
                    count: 3,
                    dst: 10,
                    a: 1,
                    b: 5
                }
            ),
            "{out:?}"
        );
        assert!(
            matches!(
                out[1],
                Op::VecBinS {
                    op: VecBinOp::Add,
                    count: 3,
                    dst: 10,
                    a: 10,
                    s: 9
                }
            ),
            "{out:?}"
        );

        // Two lanes do not shrink, so the pair stays scalar `MulAdd`s.
        assert_eq!(super::vectorize_shared_mul_add(&run[..2], 2, 2), None);

        let varying_c = vec![
            Op::MulAdd {
                dst: 10,
                a: 1,
                b: 5,
                c: 9,
            },
            Op::MulAdd {
                dst: 11,
                a: 2,
                b: 6,
                c: 10,
            },
            Op::MulAdd {
                dst: 12,
                a: 3,
                b: 7,
                c: 9,
            },
        ];
        assert_eq!(super::vectorize_shared_mul_add(&varying_c, 3, 3), None);

        let clobber = vec![
            Op::MulAdd {
                dst: 10,
                a: 1,
                b: 9,
                c: 8,
            },
            Op::MulAdd {
                dst: 11,
                a: 2,
                b: 10,
                c: 8,
            },
            Op::MulAdd {
                dst: 12,
                a: 3,
                b: 11,
                c: 8,
            },
        ];
        assert_eq!(super::vectorize_shared_mul_add(&clobber, 3, 3), None);
    }

    #[test]
    fn neg_fusion_absorbs_local_uses_and_rejects_unsafe_cases() {
        let mut add_sub = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Add {
                    dst: 10,
                    a: 2,
                    b: 5,
                },
                Op::Sub {
                    dst: 11,
                    a: 3,
                    b: 5,
                },
                Op::Add {
                    dst: 12,
                    a: 5,
                    b: 4,
                },
            ],
            32,
            Vec::new(),
        );
        super::fuse_neg_uses(&mut add_sub);
        assert_eq!(
            add_sub.ops,
            vec![
                Op::Sub {
                    dst: 10,
                    a: 2,
                    b: 1
                },
                Op::Add {
                    dst: 11,
                    a: 3,
                    b: 1
                },
                Op::Sub {
                    dst: 12,
                    a: 4,
                    b: 1
                },
            ]
        );

        let mut mul = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Mul {
                    dst: 10,
                    a: 5,
                    b: 6,
                },
            ],
            32,
            vec![(6, 2.0)],
        );
        super::fuse_neg_uses(&mut mul);
        assert!(
            matches!(
                mul.ops.as_slice(),
                [Op::Mul { dst: 10, a: 1, b }] if mul
                    .const_inits
                    .iter()
                    .any(|&(r, v)| r == *b && v.to_bits() == (-2.0f32).to_bits())
            ),
            "{:?}",
            mul.ops
        );

        let mut div = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Div {
                    dst: 10,
                    a: 6,
                    b: 5,
                },
            ],
            32,
            vec![(6, 1.0)],
        );
        super::fuse_neg_uses(&mut div);
        assert!(
            matches!(
                div.ops.as_slice(),
                [Op::Div { dst: 10, a, b: 1 }] if div
                    .const_inits
                    .iter()
                    .any(|&(r, v)| r == *a && v.to_bits() == (-1.0f32).to_bits())
            ),
            "{:?}",
            div.ops
        );

        // The source changing between the negation and its use blocks absorption.
        let mut overwritten = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Mov { dst: 1, src: 2 },
                Op::Add {
                    dst: 10,
                    a: 3,
                    b: 5,
                },
            ],
            32,
            Vec::new(),
        );
        let before = overwritten.ops.clone();
        super::fuse_neg_uses(&mut overwritten);
        assert_eq!(overwritten.ops, before);

        // A read in a later block keeps the negation.
        let mut later = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Add {
                    dst: 10,
                    a: 2,
                    b: 5,
                },
                Op::MaskPop,
                Op::Add {
                    dst: 11,
                    a: 3,
                    b: 5,
                },
            ],
            32,
            Vec::new(),
        );
        let before = later.ops.clone();
        super::fuse_neg_uses(&mut later);
        assert_eq!(later.ops, before);

        // An unsupported consumer, or a varying multiplier, also keeps it.
        let mut maxed = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Max {
                    dst: 10,
                    a: 5,
                    b: 2,
                },
            ],
            32,
            Vec::new(),
        );
        let before = maxed.ops.clone();
        super::fuse_neg_uses(&mut maxed);
        assert_eq!(maxed.ops, before);

        let mut varying_mul = compiled_shader(
            vec![
                Op::Neg { dst: 5, src: 1 },
                Op::Mul {
                    dst: 10,
                    a: 5,
                    b: 2,
                },
            ],
            32,
            Vec::new(),
        );
        let before = varying_mul.ops.clone();
        super::fuse_neg_uses(&mut varying_mul);
        assert_eq!(varying_mul.ops, before);
    }
}
