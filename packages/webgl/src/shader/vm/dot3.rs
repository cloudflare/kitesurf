// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::CmpOp;

use super::util::{
    cmp_mask4, cmp_mask4_code, get_q4, lane4_from_halves, lane4_halves, set_q4, DstSplit,
};

/// `a0*b0 + a1*b1 + a2*b2` as three independent multiplies and two adds: `mul + add + add` is a
/// 10-cycle critical path where the three-deep chain `a2.mul_add(b2, a1.mul_add(b1, a0.mul(b0)))`
/// is 12 and serialised every dot in a `6 ArgDot3 + 1 ReduceDot3` loop. The original
/// `(a0*b0 + a1*b1) + a2*b2` association keeps results bit-identical to the unfused build.
#[inline(always)]
pub(super) fn dot3(a0: Lane4, b0: Lane4, a1: Lane4, b1: Lane4, a2: Lane4, b2: Lane4) -> Lane4 {
    a0.mul(b0).add(a1.mul(b1)).add(a2.mul(b2))
}

/// Picks `min(acc, dot)` or `max(acc, dot)` with the same NaN/tie rule as `Lane4::min`/`max`.
#[inline(always)]
pub(super) fn reduce_pick(is_min: bool, acc: Lane4, dot: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if is_min {
            acc.min(dot)
        } else {
            acc.max(dot)
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let m = if is_min { dot.lt(acc) } else { dot.gt(acc) };
        Lane4::select(m, dot, acc)
    }
}
use super::{BEST_HALF_ROT, SELF_SEED_SCORE};

struct Dot3Windows<'a, const N: usize> {
    dir: &'a [Lane16; 3],
    cands: &'a [[Lane16; 3]],
    score: Option<&'a Lane16>,
    dst: &'a mut [Lane16; N],
}

/// Splits `regs` around the destination, requiring the direction, candidates and score to sit
/// outside it; any overlap or out-of-range register keeps the checked path.
fn dot3_windows<'a, const N: usize>(
    regs: &'a mut [Lane16],
    dst: u16,
    dir: u16,
    base: u16,
    score: Option<u16>,
    blocks: usize,
) -> Option<Dot3Windows<'a, N>> {
    let split = DstSplit::new(regs, dst, N)?;
    let cand_len = blocks.checked_mul(3)?;
    let dir = <&[Lane16; 3]>::try_from(split.pick(usize::from(dir), 3)?).ok()?;
    let cands = split.pick(usize::from(base), cand_len)?.as_chunks::<3>().0;
    let score = match score {
        Some(s) => {
            let window = split.pick(usize::from(s), 1)?;
            Some(<&[Lane16; 1]>::try_from(window).ok()?.first()?)
        }
        None => None,
    };
    let dst = <&mut [Lane16; N]>::try_from(split.dst).ok()?;
    Some(Dot3Windows {
        dir,
        cands,
        score,
        dst,
    })
}

/// One candidate of the arg-dot3 scan: updates the three destination quads in place and returns
/// the new best dot product. The `C` ABI returns `Lane4` in xmm1, so the caller's loop keeps
/// only GPR state across its stack check.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn arg_dot3_cand(
    dir: &[Lane16; 3],
    cand: &[Lane16; 3],
    dst: &mut [Lane16; 3],
    q_cmp: u32,
    best_lo: u64,
    best_hi: u64,
) -> Lane4 {
    let q = (q_cmp & 3) as usize;
    let cmp = (q_cmp >> 8) as u8;
    let (d0, d1, d2) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let (u, v, wv) = (cand[0].0[q], cand[1].0[q], cand[2].0[q]);
    let best = lane4_from_halves(best_lo, best_hi);
    let dot = dot3(d0, u, d1, v, d2, wv);
    let mask = cmp_mask4_code(cmp, dot, best);
    let next = Lane4::select(mask, dot, best);
    dst[0].0[q] = Lane4::select(mask, u, dst[0].0[q]);
    dst[1].0[q] = Lane4::select(mask, v, dst[1].0[q]);
    dst[2].0[q] = Lane4::select(mask, wv, dst[2].0[q]);
    next
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad(
    dir: &[Lane16; 3],
    cands: &[[Lane16; 3]],
    score: Option<&Lane16>,
    dst: &mut [Lane16; 3],
    active: &Lane16,
    seeded: bool,
    cmp: CmpOp,
    qi: usize,
) {
    let q = qi & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let q_cmp = (q as u32) | (u32::from(cmp as u8) << 8);
    let (rest, best) = if seeded {
        let Some((seed, rest_slice)) = cands.split_first() else {
            return;
        };
        let (d0, d1, d2) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
        let (a0, a1, a2) = (seed[0].0[q], seed[1].0[q], seed[2].0[q]);
        dst[0].0[q] = a0;
        dst[1].0[q] = a1;
        dst[2].0[q] = a2;
        (rest_slice, dot3(d0, a0, d1, a1, d2, a2))
    } else {
        let best = match score {
            Some(s) => s.0[q],
            None => Lane4::zero(),
        };
        (cands, best)
    };
    let (best_lo, best_hi) = lane4_halves(best);
    let (mut best_lo, mut best_hi) = (
        best_lo.rotate_left(BEST_HALF_ROT),
        best_hi.rotate_left(BEST_HALF_ROT),
    );
    for cand in rest {
        let next = arg_dot3_cand(
            dir,
            cand,
            dst,
            q_cmp,
            best_lo.rotate_right(BEST_HALF_ROT),
            best_hi.rotate_right(BEST_HALF_ROT),
        );
        let (lo, hi) = lane4_halves(next);
        best_lo = lo.rotate_left(BEST_HALF_ROT);
        best_hi = hi.rotate_left(BEST_HALF_ROT);
    }
}

/// Three consecutive quads starting at `base`: one vec3 operand of a dot product.
#[inline(always)]
fn q3(regs: &[Lane16], base: u16, q: u8) -> (Lane4, Lane4, Lane4) {
    (
        get_q4(regs, base, q),
        get_q4(regs, base.wrapping_add(1), q),
        get_q4(regs, base.wrapping_add(2), q),
    )
}

/// Writes three consecutive quads starting at `base`.
#[inline(always)]
fn wr3(regs: &mut [Lane16], base: u16, q: u8, v: (Lane4, Lane4, Lane4)) {
    set_q4(regs, base, q, v.0);
    set_q4(regs, base.wrapping_add(1), q, v.1);
    set_q4(regs, base.wrapping_add(2), q, v.2);
}

/// Outlined `Op::ArgDot3` body for the rare seed/comparison forms: one `Lane4` per live quad,
/// so dead quads cost nothing and the loop needs no register spills. The seed and comparison are
/// hoisted out of the quad loop. `count == 4` self-seeded `Gt` stays in `fast_op`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_arg_dot3_general(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    score: u16,
    count: u8,
    cmp: CmpOp,
) {
    let seeded = score == SELF_SEED_SCORE;
    let blocks = if seeded {
        usize::from(count).max(1)
    } else {
        usize::from(count)
    };
    let score_reg = if seeded { None } else { Some(score) };
    if let Some(w) = dot3_windows::<3>(regs, dst, dir, base, score_reg, blocks) {
        let Dot3Windows {
            dir,
            cands,
            score,
            dst,
        } = w;
        for_quads!(q, {
            arg_dot3_quad(dir, cands, score, dst, active, seeded, cmp, q);
        });
        return;
    }
    exec_arg_dot3_checked(regs, active, dst, dir, base, score, count, cmp);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_arg_dot3_checked(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    score: u16,
    count: u8,
    cmp: CmpOp,
) {
    let seeded = score == SELF_SEED_SCORE;
    for_quads!(q, {
        let q = q as u8;
        if active.0[usize::from(q)].mask_any() {
            let (d0, d1, d2) = q3(regs, dir, q);
            let (mut best, mut a0, mut a1, mut a2, mut off, steps) = if seeded {
                let (x0, x1, x2) = q3(regs, base, q);
                (
                    dot3(d0, x0, d1, x1, d2, x2),
                    x0,
                    x1,
                    x2,
                    base.wrapping_add(3),
                    1..count,
                )
            } else {
                let (x0, x1, x2) = q3(regs, dst, q);
                (get_q4(regs, score, q), x0, x1, x2, base, 0..count)
            };
            for _ in steps {
                let (u, v, w) = q3(regs, off, q);
                let dot = dot3(d0, u, d1, v, d2, w);
                let mask = cmp_mask4(cmp, dot, best);
                best = Lane4::select(mask, dot, best);
                a0 = Lane4::select(mask, u, a0);
                a1 = Lane4::select(mask, v, a1);
                a2 = Lane4::select(mask, w, a2);
                off = off.wrapping_add(3);
            }
            let _ = best;
            wr3(regs, dst, q, (a0, a1, a2));
        }
    });
}

/// One candidate of the reduce-dot3 scan; the `C` ABI returns the updated accumulator in xmm1.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn reduce_dot3_cand(
    dir: &[Lane16; 3],
    cand: &[Lane16; 3],
    q_min: u32,
    acc_lo: u64,
    acc_hi: u64,
) -> Lane4 {
    let q = (q_min & 3) as usize;
    let is_min = q_min & 0x100 != 0;
    let (x, y, z) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let dot = dot3(x, cand[0].0[q], y, cand[1].0[q], z, cand[2].0[q]);
    let acc = lane4_from_halves(acc_lo, acc_hi);
    reduce_pick(is_min, acc, dot)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_quad(
    dir: &[Lane16; 3],
    cands: &[[Lane16; 3]],
    dst: &mut [Lane16; 1],
    active: &Lane16,
    is_min: bool,
    qi: usize,
) {
    let q = qi & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let Some((first, rest)) = cands.split_first() else {
        return;
    };
    let (x, y, z) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let acc = dot3(x, first[0].0[q], y, first[1].0[q], z, first[2].0[q]);
    let q_min = (q as u32) | (if is_min { 0x100 } else { 0 });
    let (acc_lo, acc_hi) = lane4_halves(acc);
    let (mut acc_lo, mut acc_hi) = (
        acc_lo.rotate_left(BEST_HALF_ROT),
        acc_hi.rotate_left(BEST_HALF_ROT),
    );
    for cand in rest {
        let next = reduce_dot3_cand(
            dir,
            cand,
            q_min,
            acc_lo.rotate_right(BEST_HALF_ROT),
            acc_hi.rotate_right(BEST_HALF_ROT),
        );
        let (lo, hi) = lane4_halves(next);
        acc_lo = lo.rotate_left(BEST_HALF_ROT);
        acc_hi = hi.rotate_left(BEST_HALF_ROT);
    }
    dst[0].0[q] = lane4_from_halves(
        acc_lo.rotate_right(BEST_HALF_ROT),
        acc_hi.rotate_right(BEST_HALF_ROT),
    );
}

/// Outlined `Op::ReduceDot3` body: per-quad min/max over `count` candidate dot products.
/// `is_min` is hoisted out of the quad loop.
#[inline(never)]
pub(super) fn exec_reduce_dot3(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    count: u8,
    is_min: bool,
) {
    if count == 0 {
        return;
    }
    if let Some(w) = dot3_windows::<1>(regs, dst, dir, base, None, usize::from(count)) {
        let Dot3Windows {
            dir,
            cands,
            score: _,
            dst,
        } = w;
        for_quads!(q, {
            reduce_dot3_quad(dir, cands, dst, active, is_min, q);
        });
        return;
    }
    exec_reduce_dot3_checked(regs, active, dst, dir, base, count, is_min);
}

#[cold]
#[inline(never)]
fn exec_reduce_dot3_checked(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    count: u8,
    is_min: bool,
) {
    for_quads!(q, {
        let q = q as u8;
        if active.0[usize::from(q)].mask_any() {
            let (x, y, z) = q3(regs, dir, q);
            let (u, v, w) = q3(regs, base, q);
            let mut acc = dot3(x, u, y, v, z, w);
            let mut off = base.wrapping_add(3);
            for _ in 1..count {
                let (u, v, w) = q3(regs, off, q);
                acc = reduce_pick(is_min, acc, dot3(x, u, y, v, z, w));
                off = off.wrapping_add(3);
            }
            set_q4(regs, dst, q, acc);
        }
    });
}
