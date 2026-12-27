// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::CmpOp;

use super::util::{
    cmp_mask4, cmp_mask4_code, get_q4, lane4_from_halves, lane4_halves, lane4_half, pick_side,
    set_q4,
};
use super::{BEST_HALF_ROT, SELF_SEED_SCORE};

struct Dot3Windows<'a, const N: usize> {
    dir: &'a [Lane16; 3],
    cands: &'a [[Lane16; 3]],
    score: Option<&'a Lane16>,
    dst: &'a mut [Lane16; N],
}

fn dot3_windows<'a, const N: usize>(
    regs: &'a mut [Lane16],
    dst: u16,
    dir: u16,
    base: u16,
    score: Option<u16>,
    blocks: usize,
) -> Option<Dot3Windows<'a, N>> {
    let dst_i = usize::from(dst);
    let dst_end = dst_i.checked_add(N)?;
    if dst_end > regs.len() || dst_end > 0x1_0000 {
        return None;
    }
    let dir_i = usize::from(dir);
    let dir_end = dir_i.checked_add(3)?;
    if dir_end > regs.len() || dir_end > 0x1_0000 {
        return None;
    }
    let base_i = usize::from(base);
    let cand_len = blocks.checked_mul(3)?;
    let base_end = base_i.checked_add(cand_len)?;
    if base_end > regs.len() || base_end > 0x1_0000 {
        return None;
    }
    let score_i = match score {
        Some(s) => {
            let i = usize::from(s);
            if i >= regs.len() {
                return None;
            }
            Some(i)
        }
        None => None,
    };
    let overlaps = |start: usize, len: usize| start < dst_end && dst_i < start + len;
    if overlaps(dir_i, 3) || overlaps(base_i, cand_len) {
        return None;
    }
    if let Some(i) = score_i {
        if dst_i <= i && i < dst_end {
            return None;
        }
    }
    let (head, rest) = regs.split_at_mut(dst_i);
    let head: &'a [Lane16] = head;
    let (dst_slice, tail) = rest.split_at_mut(N);
    let tail: &'a [Lane16] = tail;
    let dst = <&mut [Lane16; N]>::try_from(dst_slice).ok()?;
    let dir_slice = pick_side(head, tail, dst_i, N, dir_i, 3)?;
    let dir = <&[Lane16; 3]>::try_from(dir_slice).ok()?;
    let cand_slice = pick_side(head, tail, dst_i, N, base_i, cand_len)?;
    let cands = cand_slice.as_chunks::<3>().0;
    let score = match score_i {
        Some(i) => {
            let s = pick_side(head, tail, dst_i, N, i, 1)?;
            Some(<&[Lane16; 1]>::try_from(s).ok()?.first()?)
        }
        None => None,
    };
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
    let dot = d0.mul(u).add(d1.mul(v)).add(d2.mul(wv));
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
        (rest_slice, d0.mul(a0).add(d1.mul(a1)).add(d2.mul(a2)))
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

/// One candidate of the checked arg-dot3 scan, returning the requested half of the updated quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_best_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    cmp: CmpOp,
    best_lo: u64,
    best_hi: u64,
    high: bool,
) -> u64 {
    let (d0, d1, d2) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let dot = d0
        .mul(get_q4(regs, off, q))
        .add(d1.mul(get_q4(regs, off.wrapping_add(1), q)))
        .add(d2.mul(get_q4(regs, off.wrapping_add(2), q)));
    let best = lane4_from_halves(best_lo, best_hi);
    lane4_half(Lane4::select(cmp_mask4(cmp, dot, best), dot, best), high)
}

/// One candidate's component select for the checked arg-dot3 scan.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_acc_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    cmp: CmpOp,
    comp: u8,
    best_lo: u64,
    best_hi: u64,
    acc_lo: u64,
    acc_hi: u64,
    high: bool,
) -> u64 {
    let (d0, d1, d2) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let (u, v, w) = (
        get_q4(regs, off, q),
        get_q4(regs, off.wrapping_add(1), q),
        get_q4(regs, off.wrapping_add(2), q),
    );
    let dot = d0.mul(u).add(d1.mul(v)).add(d2.mul(w));
    let best = lane4_from_halves(best_lo, best_hi);
    let mask = cmp_mask4(cmp, dot, best);
    let cand = match comp {
        0 => u,
        1 => v,
        _ => w,
    };
    let acc = lane4_from_halves(acc_lo, acc_hi);
    lane4_half(Lane4::select(mask, cand, acc), high)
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
            let (mut bl, mut bh);
            let (mut a0l, mut a0h);
            let (mut a1l, mut a1h);
            let (mut a2l, mut a2h);
            let mut off;
            if seeded {
                let (x0, x1, x2) = (
                    get_q4(regs, base, q),
                    get_q4(regs, base.wrapping_add(1), q),
                    get_q4(regs, base.wrapping_add(2), q),
                );
                let (d0, d1, d2) = (
                    get_q4(regs, dir, q),
                    get_q4(regs, dir.wrapping_add(1), q),
                    get_q4(regs, dir.wrapping_add(2), q),
                );
                (bl, bh) = lane4_halves(d0.mul(x0).add(d1.mul(x1)).add(d2.mul(x2)));
                (a0l, a0h) = lane4_halves(x0);
                (a1l, a1h) = lane4_halves(x1);
                (a2l, a2h) = lane4_halves(x2);
                off = base.wrapping_add(3);
            } else {
                (bl, bh) = lane4_halves(get_q4(regs, score, q));
                (a0l, a0h) = lane4_halves(get_q4(regs, dst, q));
                (a1l, a1h) = lane4_halves(get_q4(regs, dst.wrapping_add(1), q));
                (a2l, a2h) = lane4_halves(get_q4(regs, dst.wrapping_add(2), q));
                off = base;
            }
            for _ in if seeded { 1..count } else { 0..count } {
                let nbl = arg_dot3_best_step(regs, dir, off, q, cmp, bl, bh, false);
                let nbh = arg_dot3_best_step(regs, dir, off, q, cmp, bl, bh, true);
                let n0l = arg_dot3_acc_step(regs, dir, off, q, cmp, 0, bl, bh, a0l, a0h, false);
                let n0h = arg_dot3_acc_step(regs, dir, off, q, cmp, 0, bl, bh, a0l, a0h, true);
                let n1l = arg_dot3_acc_step(regs, dir, off, q, cmp, 1, bl, bh, a1l, a1h, false);
                let n1h = arg_dot3_acc_step(regs, dir, off, q, cmp, 1, bl, bh, a1l, a1h, true);
                let n2l = arg_dot3_acc_step(regs, dir, off, q, cmp, 2, bl, bh, a2l, a2h, false);
                let n2h = arg_dot3_acc_step(regs, dir, off, q, cmp, 2, bl, bh, a2l, a2h, true);
                bl = nbl;
                bh = nbh;
                a0l = n0l;
                a0h = n0h;
                a1l = n1l;
                a1h = n1h;
                a2l = n2l;
                a2h = n2h;
                off = off.wrapping_add(3);
            }
            set_q4(regs, dst, q, lane4_from_halves(a0l, a0h));
            set_q4(regs, dst.wrapping_add(1), q, lane4_from_halves(a1l, a1h));
            set_q4(regs, dst.wrapping_add(2), q, lane4_from_halves(a2l, a2h));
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
    let dot = x
        .mul(cand[0].0[q])
        .add(y.mul(cand[1].0[q]))
        .add(z.mul(cand[2].0[q]));
    let acc = lane4_from_halves(acc_lo, acc_hi);
    let mask = if is_min {
        Lane4::all_ones()
    } else {
        Lane4::zero()
    };
    Lane4::select(mask, acc.min(dot), acc.max(dot))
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
    let acc = x
        .mul(first[0].0[q])
        .add(y.mul(first[1].0[q]))
        .add(z.mul(first[2].0[q]));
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

/// One candidate of the checked reduce-dot3 scan, returning the requested half of the accumulator.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    is_min: bool,
    acc_lo: u64,
    acc_hi: u64,
    high: bool,
) -> u64 {
    let (x, y, z) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let dot = x
        .mul(get_q4(regs, off, q))
        .add(y.mul(get_q4(regs, off.wrapping_add(1), q)))
        .add(z.mul(get_q4(regs, off.wrapping_add(2), q)));
    let acc = lane4_from_halves(acc_lo, acc_hi);
    let next = if is_min { acc.min(dot) } else { acc.max(dot) };
    lane4_half(next, high)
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
            let (x, y, z) = (
                get_q4(regs, dir, q),
                get_q4(regs, dir.wrapping_add(1), q),
                get_q4(regs, dir.wrapping_add(2), q),
            );
            let acc = x
                .mul(get_q4(regs, base, q))
                .add(y.mul(get_q4(regs, base.wrapping_add(1), q)))
                .add(z.mul(get_q4(regs, base.wrapping_add(2), q)));
            let (mut al, mut ah) = lane4_halves(acc);
            let mut off = base.wrapping_add(3);
            for _ in 1..count {
                let nl = reduce_dot3_step(regs, dir, off, q, is_min, al, ah, false);
                let nh = reduce_dot3_step(regs, dir, off, q, is_min, al, ah, true);
                al = nl;
                ah = nh;
                off = off.wrapping_add(3);
            }
            set_q4(regs, dst, q, lane4_from_halves(al, ah));
        }
    });
}
