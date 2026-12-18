// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{CmpOp, MASK_STACK_DEPTH};

/// Picks a register window from the read-only halves around a mutable destination window.
pub(super) fn pick_side<'a>(
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst_start: usize,
    dst_len: usize,
    start: usize,
    len: usize,
) -> Option<&'a [Lane16]> {
    let end = start.checked_add(len)?;
    let dst_end = dst_start + dst_len;
    if end <= dst_start {
        head.get(start..end)
    } else if start >= dst_end {
        let rel = start - dst_end;
        tail.get(rel..rel + len)
    } else {
        None
    }
}

/// A destination register window split out of the file, with the read-only head and tail that
/// source windows can be picked from without a per-element bounds check.
pub(super) struct DstSplit<'a> {
    pub(super) head: &'a [Lane16],
    pub(super) tail: &'a [Lane16],
    pub(super) dst_start: usize,
    pub(super) dst: &'a mut [Lane16],
}

impl<'a> DstSplit<'a> {
    pub(super) fn new(regs: &'a mut [Lane16], dst: u16, count: usize) -> Option<Self> {
        let dst_start = usize::from(dst);
        let dst_end = dst_start.checked_add(count)?;
        if dst_end > regs.len() || dst_end > 0x1_0000 {
            return None;
        }
        let (head, rest) = regs.split_at_mut(dst_start);
        let head: &'a [Lane16] = head;
        let (dst, tail) = rest.split_at_mut(count);
        Some(Self {
            head,
            tail,
            dst_start,
            dst,
        })
    }

    pub(super) fn pick(&self, start: usize, len: usize) -> Option<&'a [Lane16]> {
        if start.checked_add(len)? > 0x1_0000 {
            return None;
        }
        pick_side(
            self.head,
            self.tail,
            self.dst_start,
            self.dst.len(),
            start,
            len,
        )
    }
}

#[inline(always)]
pub(super) fn st(stack: &[Lane16; MASK_STACK_DEPTH], sp: usize) -> Lane16 {
    stack[sp & (MASK_STACK_DEPTH - 1)]
}

#[inline(always)]
pub(super) fn st_set(stack: &mut [Lane16; MASK_STACK_DEPTH], sp: usize, v: Lane16) {
    stack[sp & (MASK_STACK_DEPTH - 1)] = v;
}

/// Saturates at the top slot; `verify` already rejects nesting that deep.
#[inline(always)]
pub(super) fn push_depth(sp: &mut usize) {
    if *sp + 1 < MASK_STACK_DEPTH {
        *sp += 1;
    }
}

/// GLSL `clamp(floor(v), 0, len - 1)` as a register offset index.
#[inline(always)]
pub(super) fn index_clamp(v: f32, len: u16) -> usize {
    if len == 0 {
        return 0;
    }
    let hi = f32::from(len - 1);
    let k = v.floor().clamp(0.0, hi);
    k as usize
}

/// Canonical all-ones/zero lane mask from a truthy boolean lane: nonzero lanes become all-ones.
#[inline(always)]
pub(super) fn mask_from_nonzero(v: Lane16) -> Lane16 {
    v.ne(Lane16::zero())
}

/// Recomputes the live mask after an op installs `next` on top of the mask stack.
#[inline(always)]
pub(super) fn activate(next: Lane16, retired: Lane16, all_alive: bool) -> Lane16 {
    if all_alive {
        next
    } else {
        next.andnot(retired)
    }
}

/// Mask pushed by a loop header for `cond`. A lane-uniform condition at the coverage root
/// admits the inactive quad lanes as helper invocations, so loop-carried values (like an
/// induction variable read by `dFdx`/`dFdy`/`fwidth` or implicit LOD) stay in sync across the
/// quad instead of freezing inactive lanes at their pre-loop value.
#[inline(always)]
pub(super) fn loop_cond_mask(parent: Lane16, root: Lane16, cond: Lane16) -> Lane16 {
    let same_parent = parent.0.map(|q| q.to_bits()) == root.0.map(|q| q.to_bits());
    if same_parent && cond.mask_all() {
        cond
    } else {
        parent.and(cond)
    }
}

/// Reads one 2x2 quad from a saturating register file.
#[inline(always)]
pub(super) fn rd_lane4(regs: &[Lane16], i: u16, q: usize) -> Lane4 {
    regs.get(usize::from(i))
        .map_or_else(Lane4::zero, |v| v.0[q])
}

/// Writes one 2x2 quad, ignoring an out-of-range register.
#[inline(always)]
pub(super) fn wr_lane4(regs: &mut [Lane16], i: u16, q: usize, v: Lane4) {
    if let Some(slot) = regs.get_mut(usize::from(i)) {
        slot.0[q] = v;
    }
}

/// Quad `q` of register `i` from the variable-length register file.
#[inline(always)]
pub(super) fn get_q4(regs: &[Lane16], i: u16, q: u8) -> Lane4 {
    regs.get(i as usize)
        .map_or_else(Lane4::zero, |v| v.0[usize::from(q & 3)])
}

/// Writes quad `q` of register `i`, ignoring an out-of-range register.
#[inline(always)]
pub(super) fn set_q4(regs: &mut [Lane16], i: u16, q: u8, v: Lane4) {
    if let Some(slot) = regs.get_mut(i as usize) {
        slot.0[usize::from(q & 3)] = v;
    }
}

#[inline(always)]
pub(super) fn cmp_mask(op: CmpOp, a: Lane16, b: Lane16) -> Lane16 {
    match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    }
}

/// The same comparison over one 2x2 quad.
#[inline(always)]
pub(super) fn cmp_mask4(op: CmpOp, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    }
}

/// `cmp_mask4` keyed by the `CmpOp` byte, for helpers that take scalar operands.
#[inline(always)]
pub(super) fn cmp_mask4_code(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        0 => a.lt(b),
        1 => a.le(b),
        2 => a.gt(b),
        3 => a.ge(b),
        4 => a.eq(b),
        _ => a.ne(b),
    }
}

/// Scalar halves carry quad state across the checked-loop helpers in GPRs, so the loop's stack
/// check never spills XMM registers.
#[inline(always)]
pub(super) fn lane4_from_halves(lo: u64, hi: u64) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i64x2(lo as i64, hi as i64))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::from_f32s(
            f32::from_bits(lo as u32),
            f32::from_bits((lo >> 32) as u32),
            f32::from_bits(hi as u32),
            f32::from_bits((hi >> 32) as u32),
        )
    }
}

#[inline(always)]
pub(super) fn lane4_halves(v: Lane4) -> (u64, u64) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        (
            core::arch::wasm32::i64x2_extract_lane::<0>(v.0) as u64,
            core::arch::wasm32::i64x2_extract_lane::<1>(v.0) as u64,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let [b0, b1, b2, b3] = v.to_bits();
        (
            u64::from(b0) | (u64::from(b1) << 32),
            u64::from(b2) | (u64::from(b3) << 32),
        )
    }
}

#[inline(always)]
pub(super) fn lane4_half(v: Lane4, high: bool) -> u64 {
    let [b0, b1, b2, b3] = v.to_bits();
    if high {
        u64::from(b2) | (u64::from(b3) << 32)
    } else {
        u64::from(b0) | (u64::from(b1) << 32)
    }
}
