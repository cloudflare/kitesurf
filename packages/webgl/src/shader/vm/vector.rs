// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{Op, VecBinOp, VecUnOp, MAX_OUTS};

use super::util::{get_q4, lane4_from_halves, lane4_halves, mask_from_nonzero, set_q4, DstSplit};
use super::{rd, wr, Outs, RegFile};

/// One `VecBinOp` over one 2x2 quad, matching `bin_apply` lane for lane.
#[inline(always)]
fn bin_apply4(op: VecBinOp, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        VecBinOp::Add => a.add(b),
        VecBinOp::Sub => a.sub(b),
        VecBinOp::Mul => a.mul(b),
        VecBinOp::Div => a.div(b),
        VecBinOp::Min => a.min(b),
        VecBinOp::Max => a.max(b),
        VecBinOp::Step => b.ge(a).and(Lane4::splat_f32(1.0)),
        VecBinOp::StepR => a.ge(b).and(Lane4::splat_f32(1.0)),
        VecBinOp::SubR => b.sub(a),
        VecBinOp::DivR => b.div(a),
    }
}

/// One `VecUnOp` over one 2x2 quad.
#[inline(always)]
fn un_apply4(op: VecUnOp, a: Lane4) -> Lane4 {
    match op {
        VecUnOp::Neg => a.neg(),
        VecUnOp::Abs => a.abs(),
        VecUnOp::Sqrt => a.sqrt(),
        VecUnOp::Floor => a.floor(),
        VecUnOp::Fract => a.fract(),
        VecUnOp::Exp => a.exp(),
        VecUnOp::Exp2 => a.exp2(),
        VecUnOp::Sin => a.sin(),
        VecUnOp::Cos => a.cos(),
    }
}

/// One `VecBinOp` over a `Lane16` for the checked fallback.
#[inline(always)]
fn bin_apply(op: VecBinOp, a: Lane16, b: Lane16) -> Lane16 {
    a.map2(b, |x, y| bin_apply4(op, x, y))
}

/// One `VecUnOp` over a `Lane16` for the checked fallback.
#[inline(always)]
fn un_apply(op: VecUnOp, a: Lane16) -> Lane16 {
    a.map1(|l| un_apply4(op, l))
}

#[inline(never)]
fn un_math_quad<R: RegFile>(regs: &mut R, op: VecUnOp, dst: u16, src: u16, q: u8) {
    let v = regs.get_q4(src, q);
    regs.set_q4(dst, q, un_apply4(op, v));
}

/// One register of a heavy `VecUn`, one live quad at a time; a dead quad keeps its old lanes.
#[inline(never)]
fn un_math_quad_reg<R: RegFile>(regs: &mut R, op: VecUnOp, dst: u16, src: u16, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            un_math_quad(regs, op, dst, src, q as u8);
        }
    });
}

/// Computes a heavy `VecUn` one live quad at a time, matching the scalar transcendental path.
#[inline(never)]
pub(super) fn exec_vec_un_math<R: RegFile>(
    regs: &mut R,
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    for l in 0..u16::from(count) {
        un_math_quad_reg(regs, op, dst.wrapping_add(l), src.wrapping_add(l), active);
    }
}

#[inline(never)]
fn vec_mov_one(d: &mut Lane16, src: &Lane16) {
    *d = *src;
}

#[inline(never)]
fn vec_masked_mov_one(d: &mut Lane16, src: &Lane16, active: &Lane16) {
    for_quads!(q, {
        d.0[q] = Lane4::select(active.0[q], src.0[q], d.0[q]);
    });
}

#[inline(never)]
fn vec_bin_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bin_apply4(op, av, bv);
    });
}

#[inline(never)]
fn vec_bin_s_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, s: &Lane16) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bin_apply4(op, av, s.0[q]);
    });
}

#[inline(never)]
fn vec_un_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>) {
    for_quads!(q, {
        let sv = match src {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = un_apply4(op, sv);
    });
}

#[inline(never)]
fn vec_un_math_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            let sv = match src {
                Some(v) => v.0[q],
                None => d.0[q],
            };
            d.0[q] = un_apply4(op, sv);
        }
    });
}

#[inline(never)]
fn vec_fmadd_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_add(s.0[q], cv);
    });
}

#[inline(never)]
fn vec_masked_fmadd_s_one(
    d: &mut Lane16,
    a: Option<&Lane16>,
    s: &Lane16,
    c: Option<&Lane16>,
    active: &Lane16,
    all_active: bool,
) {
    for_quads!(q, {
        let old = d.0[q];
        let av = match a {
            Some(v) => v.0[q],
            None => old,
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => old,
        };
        let v = av.mul_add(s.0[q], cv);
        d.0[q] = if all_active {
            v
        } else {
            Lane4::select(active.0[q], v, old)
        };
    });
}

#[inline(never)]
fn vec_fmadd_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_add(bv, cv);
    });
}

#[inline(never)]
fn vec_fmsub_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_sub(s.0[q], cv);
    });
}

#[inline(never)]
fn vec_select_one(d: &mut Lane16, cond: &Lane16, t: Option<&Lane16>, f: Option<&Lane16>) {
    for_quads!(q, {
        let tv = match t {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let fv = match f {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = Lane4::select(cond.0[q], tv, fv);
    });
}

#[inline(never)]
fn vec_mix_s_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, t: &Lane16) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bv.sub(av).mul_add(t.0[q], av);
    });
}

#[inline(never)]
fn vec_clamp_s_one(d: &mut Lane16, src: Option<&Lane16>, lo: &Lane16, hi: &Lane16) {
    for_quads!(q, {
        let sv = match src {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = sv.max(lo.0[q]).min(hi.0[q]);
    });
}

#[inline(never)]
fn exec_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) {
    if try_vec_mov(regs, dst, src, count).is_none() {
        vec_mov_checked(regs, dst, src, count);
    }
}

#[inline(always)]
fn try_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 || dst == src {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_win = split.pick(usize::from(src), count_i)?;
    let dst_win = split.dst;
    for (d, v) in dst_win.iter_mut().zip(src_win) {
        vec_mov_one(d, v);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_mov_checked(regs: &mut [Lane16], dst: u16, src: u16, count: u8) {
    for k in 0..u16::from(count) {
        let v = rd(regs, src.wrapping_add(k));
        wr(regs, dst.wrapping_add(k), v);
    }
}

#[inline(never)]
fn exec_vec_masked_mov(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    if try_vec_masked_mov(regs, dst, src, count, active, all_active).is_none() {
        vec_masked_mov_checked(regs, dst, src, count, active, all_active);
    }
}

#[inline(always)]
fn try_vec_masked_mov(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 || dst == src {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_win = split.pick(usize::from(src), count_i)?;
    let dst_win = split.dst;
    if all_active {
        for (d, v) in dst_win.iter_mut().zip(src_win) {
            vec_mov_one(d, v);
        }
    } else {
        for (d, v) in dst_win.iter_mut().zip(src_win) {
            vec_masked_mov_one(d, v, active);
        }
    }
    Some(())
}

/// One register of the checked masked-move loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn vec_masked_mov_step(regs: &mut [Lane16], dst_src: u32, active: &Lane16, flags: u32) {
    let dst = dst_src as u16;
    let src = (dst_src >> 16) as u16;
    let k = (flags & 0xff) as u16;
    let all_active = flags & 0x100 != 0;
    let v = rd(regs, src.wrapping_add(k));
    let d = dst.wrapping_add(k);
    let old = rd(regs, d);
    wr(
        regs,
        d,
        if all_active {
            v
        } else {
            Lane16::select(*active, v, old)
        },
    );
}

#[cold]
#[inline(never)]
fn vec_masked_mov_checked(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    let dst_src = u32::from(dst) | (u32::from(src) << 16);
    let flags = if all_active { 0x100 } else { 0 };
    for k in 0..u16::from(count) {
        vec_masked_mov_step(regs, dst_src, active, flags | u32::from(k));
    }
}

#[inline(never)]
fn exec_vec_bin(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, count: u8) {
    if try_vec_bin(regs, op, dst, a, b, count).is_none() {
        vec_bin_checked(regs, op, dst, a, b, count);
    }
}

#[inline(always)]
fn try_vec_bin(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    b: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        vec_bin_one(op, d, av, bv);
    }
    Some(())
}

/// One register of the checked binary loop; the caller's loop keeps no vector across its stack
/// check.
#[inline(never)]
fn vec_bin_step(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, k: u16) {
    let v = bin_apply(op, rd(regs, a.wrapping_add(k)), rd(regs, b.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_bin_checked(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, count: u8) {
    for k in 0..u16::from(count) {
        vec_bin_step(regs, op, dst, a, b, k);
    }
}

#[inline(never)]
fn exec_vec_bin_s(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, s: u16, count: u8) {
    if try_vec_bin_s(regs, op, dst, a, s, count).is_none() {
        vec_bin_s_checked(regs, op, dst, a, s, count);
    }
}

#[inline(always)]
fn try_vec_bin_s(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    s: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let a_in = usize::from(a) == split.dst_start;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        vec_bin_s_one(op, d, av, s_ref);
    }
    Some(())
}

/// One register of the checked scalar-binary loop. The scalar snapshot crosses in eight GPR
/// halves, so the caller's loop keeps no vector live across its stack check.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_bin_s_step(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = bin_apply(op, rd(regs, a.wrapping_add(k)), sv);
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_bin_s_checked(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, s: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_bin_s_step(regs, op, dst, a, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
fn exec_vec_un(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) {
    if try_vec_un(regs, op, dst, src, count).is_none() {
        vec_un_checked(regs, op, dst, src, count);
    }
}

#[inline(always)]
fn try_vec_un(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_un_one(op, d, sv);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_un_checked(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) {
    for k in 0..u16::from(count) {
        let v = un_apply(op, rd(regs, src.wrapping_add(k)));
        wr(regs, dst.wrapping_add(k), v);
    }
}

#[inline(never)]
fn exec_vec_un_math_slice(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    if try_vec_un_math_slice(regs, op, count, dst, src, active).is_none() {
        vec_un_math_checked(regs, op, count, dst, src, active);
    }
}

#[inline(always)]
fn try_vec_un_math_slice(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_un_math_one(op, d, sv, active);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_un_math_checked(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    for l in 0..u16::from(count) {
        for q in 0..4u8 {
            if !active.0[usize::from(q & 3)].mask_any() {
                continue;
            }
            let v = get_q4(regs, src.wrapping_add(l), q);
            set_q4(regs, dst.wrapping_add(l), q, un_apply4(op, v));
        }
    }
}

#[inline(never)]
fn exec_vec_fmadd_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    if try_vec_fmadd_s(regs, dst, a, s, c, count).is_none() {
        vec_fmadd_s_checked(regs, dst, a, s, c, count);
    }
}

#[inline(always)]
fn try_vec_fmadd_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmadd_s_one(d, av, s_ref, cv);
    }
    Some(())
}

/// One register of the checked scalar-fmadd loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_fmadd_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = rd(regs, a.wrapping_add(k)).mul_add(sv, rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmadd_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_fmadd_s_step(regs, dst, a, c, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_vec_masked_fmadd_s(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    if try_vec_masked_fmadd_s(regs, dst, a, s, c, count, active, all_active).is_none() {
        vec_masked_fmadd_s_checked(regs, dst, a, s, c, count, active, all_active);
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn try_vec_masked_fmadd_s(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_masked_fmadd_s_one(d, av, s_ref, cv, active, all_active);
    }
    Some(())
}

/// One quad of the checked masked fmadd loop; it writes the quad directly so the caller's loop
/// keeps only scalar operands across its stack check.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn masked_fmadd_s_quad(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    q: u8,
    s0: u32,
    s1: u32,
    s2: u32,
    s3: u32,
    active: &Lane16,
    all_active: bool,
) {
    let sv = Lane4::from_f32s(
        f32::from_bits(s0),
        f32::from_bits(s1),
        f32::from_bits(s2),
        f32::from_bits(s3),
    );
    let v = get_q4(regs, a, q).mul_add(sv, get_q4(regs, c, q));
    let old = get_q4(regs, dst, q);
    let out = if all_active {
        v
    } else {
        Lane4::select(active.0[usize::from(q)], v, old)
    };
    set_q4(regs, dst, q, out);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vec_masked_fmadd_s_checked(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    let count = u16::from(count);
    for_quads!(q, {
        let q = q as u8;
        let sv = get_q4(regs, s, q).to_bits();
        for k in 0..count {
            masked_fmadd_s_quad(
                regs,
                dst.wrapping_add(k),
                a.wrapping_add(k),
                c.wrapping_add(k),
                q,
                sv[0],
                sv[1],
                sv[2],
                sv[3],
                active,
                all_active,
            );
        }
    });
}

#[inline(never)]
fn exec_vec_fmadd(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) {
    if try_vec_fmadd(regs, dst, a, b, c, count).is_none() {
        vec_fmadd_checked(regs, dst, a, b, c, count);
    }
}

#[inline(always)]
fn try_vec_fmadd(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmadd_one(d, av, bv, cv);
    }
    Some(())
}

/// One register of the checked fmadd loop; the caller's loop keeps no vector across its stack
/// check.
#[inline(never)]
fn vec_fmadd_step(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, k: u16) {
    let v = rd(regs, a.wrapping_add(k))
        .mul_add(rd(regs, b.wrapping_add(k)), rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmadd_checked(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) {
    for k in 0..u16::from(count) {
        vec_fmadd_step(regs, dst, a, b, c, k);
    }
}

#[inline(never)]
fn exec_vec_fmsub_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    if try_vec_fmsub_s(regs, dst, a, s, c, count).is_none() {
        vec_fmsub_s_checked(regs, dst, a, s, c, count);
    }
}

#[inline(always)]
fn try_vec_fmsub_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmsub_s_one(d, av, s_ref, cv);
    }
    Some(())
}

/// One register of the checked scalar-fmsub loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_fmsub_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = rd(regs, a.wrapping_add(k)).mul_sub(sv, rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmsub_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_fmsub_s_step(regs, dst, a, c, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
fn exec_vec_select(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    if try_vec_select(regs, dst, cond, t, f, count).is_none() {
        vec_select_checked(regs, dst, cond, t, f, count);
    }
}

#[inline(always)]
fn try_vec_select(
    regs: &mut [Lane16],
    dst: u16,
    cond: u16,
    t: u16,
    f: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let t_in = usize::from(t) == dst_i;
    let f_in = usize::from(f) == dst_i;
    let t_win = if t_in {
        None
    } else {
        Some(split.pick(usize::from(t), count_i)?)
    };
    let f_win = if f_in {
        None
    } else {
        Some(split.pick(usize::from(f), count_i)?)
    };
    let cond_ref = mask_from_nonzero(*split.pick(usize::from(cond), 1)?.first()?);
    let dst_win = split.dst;
    let mut t_it = t_win.map(|w| w.iter());
    let mut f_it = f_win.map(|w| w.iter());
    for d in dst_win {
        let tv = t_it.as_mut().and_then(|it| it.next());
        let fv = f_it.as_mut().and_then(|it| it.next());
        vec_select_one(d, &cond_ref, tv, fv);
    }
    Some(())
}

/// One register of the checked select loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_select_step(
    regs: &mut [Lane16],
    dst: u16,
    t: u16,
    f: u16,
    k: u16,
    c0l: u64,
    c0h: u64,
    c1l: u64,
    c1h: u64,
    c2l: u64,
    c2h: u64,
    c3l: u64,
    c3h: u64,
) {
    let cv = Lane16([
        lane4_from_halves(c0l, c0h),
        lane4_from_halves(c1l, c1h),
        lane4_from_halves(c2l, c2h),
        lane4_from_halves(c3l, c3h),
    ]);
    let v = Lane16::select(cv, rd(regs, t.wrapping_add(k)), rd(regs, f.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_select_checked(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    let cv = mask_from_nonzero(rd(regs, cond));
    let (c0l, c0h) = lane4_halves(cv.0[0]);
    let (c1l, c1h) = lane4_halves(cv.0[1]);
    let (c2l, c2h) = lane4_halves(cv.0[2]);
    let (c3l, c3h) = lane4_halves(cv.0[3]);
    for k in 0..u16::from(count) {
        vec_select_step(regs, dst, t, f, k, c0l, c0h, c1l, c1h, c2l, c2h, c3l, c3h);
    }
}

#[inline(never)]
fn exec_vec_mix_s(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    if try_vec_mix_s(regs, dst, a, b, t, count).is_none() {
        vec_mix_s_checked(regs, dst, a, b, t, count);
    }
}

#[inline(always)]
fn try_vec_mix_s(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let t_ref = split.pick(usize::from(t), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        vec_mix_s_one(d, av, bv, t_ref);
    }
    Some(())
}

/// One register of the checked mix loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_mix_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    b: u16,
    k: u16,
    t0l: u64,
    t0h: u64,
    t1l: u64,
    t1h: u64,
    t2l: u64,
    t2h: u64,
    t3l: u64,
    t3h: u64,
) {
    let tv = Lane16([
        lane4_from_halves(t0l, t0h),
        lane4_from_halves(t1l, t1h),
        lane4_from_halves(t2l, t2h),
        lane4_from_halves(t3l, t3h),
    ]);
    let av = rd(regs, a.wrapping_add(k));
    let v = rd(regs, b.wrapping_add(k)).sub(av).mul_add(tv, av);
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_mix_s_checked(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    let tv = rd(regs, t);
    let (t0l, t0h) = lane4_halves(tv.0[0]);
    let (t1l, t1h) = lane4_halves(tv.0[1]);
    let (t2l, t2h) = lane4_halves(tv.0[2]);
    let (t3l, t3h) = lane4_halves(tv.0[3]);
    for k in 0..u16::from(count) {
        vec_mix_s_step(regs, dst, a, b, k, t0l, t0h, t1l, t1h, t2l, t2h, t3l, t3h);
    }
}

#[inline(never)]
fn exec_vec_clamp_s(regs: &mut [Lane16], dst: u16, src: u16, lo: u16, hi: u16, count: u8) {
    if try_vec_clamp_s(regs, dst, src, lo, hi, count).is_none() {
        vec_clamp_s_checked(regs, dst, src, lo, hi, count);
    }
}

#[inline(always)]
fn try_vec_clamp_s(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    lo: u16,
    hi: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let lo_ref = split.pick(usize::from(lo), 1)?.first()?;
    let hi_ref = split.pick(usize::from(hi), 1)?.first()?;
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_clamp_s_one(d, sv, lo_ref, hi_ref);
    }
    Some(())
}

/// One quad of the checked clamp loop; it writes the quad directly so the caller's loop keeps
/// only scalar operands across its stack check.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn clamp_s_quad(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    q: u8,
    lo0: u32,
    lo1: u32,
    lo2: u32,
    lo3: u32,
    hi0: u32,
    hi1: u32,
    hi2: u32,
    hi3: u32,
) {
    let lov = Lane4::from_f32s(
        f32::from_bits(lo0),
        f32::from_bits(lo1),
        f32::from_bits(lo2),
        f32::from_bits(lo3),
    );
    let hiv = Lane4::from_f32s(
        f32::from_bits(hi0),
        f32::from_bits(hi1),
        f32::from_bits(hi2),
        f32::from_bits(hi3),
    );
    let v = get_q4(regs, src, q).max(lov).min(hiv);
    set_q4(regs, dst, q, v);
}

#[cold]
#[inline(never)]
fn vec_clamp_s_checked(regs: &mut [Lane16], dst: u16, src: u16, lo: u16, hi: u16, count: u8) {
    let count = u16::from(count);
    for_quads!(q, {
        let q = q as u8;
        let lov = get_q4(regs, lo, q).to_bits();
        let hiv = get_q4(regs, hi, q).to_bits();
        for k in 0..count {
            clamp_s_quad(
                regs,
                dst.wrapping_add(k),
                src.wrapping_add(k),
                q,
                lov[0],
                lov[1],
                lov[2],
                lov[3],
                hiv[0],
                hiv[1],
                hiv[2],
                hiv[3],
            );
        }
    });
}

/// Runs one elementwise vector op. One shared body keeps both interpreters from carrying their
/// own copy, and its two call sites keep `wasm-opt -O3` from folding it into `fast_op::run`.
#[inline(never)]
pub(super) fn exec_vec_op(regs: &mut [Lane16], op: Op, active: &Lane16, all_active: bool) {
    match op {
        Op::VecMov { count, dst, src } => exec_vec_mov(regs, dst, src, count),
        Op::VecMaskedMov { count, dst, src } => {
            exec_vec_masked_mov(regs, dst, src, count, active, all_active);
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => exec_vec_bin(regs, op, dst, a, b, count),
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => exec_vec_bin_s(regs, op, dst, a, s, count),
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => match op {
            VecUnOp::Exp | VecUnOp::Exp2 | VecUnOp::Sin | VecUnOp::Cos => {
                exec_vec_un_math_slice(regs, op, count, dst, src, active);
            }
            _ => exec_vec_un(regs, op, dst, src, count),
        },
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_fmadd_s(regs, dst, a, s, c, count);
        }
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_masked_fmadd_s(regs, dst, a, s, c, count, active, all_active);
        }
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => {
            exec_vec_fmadd(regs, dst, a, b, c, count);
        }
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_fmsub_s(regs, dst, a, s, c, count);
        }
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => {
            exec_vec_select(regs, dst, cond, t, f, count);
        }
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => {
            exec_vec_mix_s(regs, dst, a, b, t, count);
        }
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => {
            exec_vec_clamp_s(regs, dst, src, lo, hi, count);
        }
        _ => {}
    }
}

#[inline(always)]
pub(super) fn vec_load_input(
    regs: &mut [Lane16],
    inputs: &[Lane16],
    dst: u16,
    slot: u16,
    count: u8,
) -> bool {
    let count_i = usize::from(count);
    if count_i == 0 {
        return true;
    }
    let dst_i = usize::from(dst);
    let Some(dst_end) = dst_i.checked_add(count_i) else {
        return false;
    };
    if dst_end > regs.len() || dst_end > 0x1_0000 {
        return false;
    }
    let slot_i = usize::from(slot);
    let Some(src_win) = inputs.get(slot_i..slot_i + count_i) else {
        return false;
    };
    let Some(dst_win) = regs.get_mut(dst_i..dst_end) else {
        return false;
    };
    for (d, v) in dst_win.iter_mut().zip(src_win) {
        vec_mov_one(d, v);
    }
    true
}

#[cold]
#[inline(never)]
pub(super) fn vec_load_input_checked(
    regs: &mut [Lane16],
    inputs: &[Lane16],
    dst: u16,
    slot: u16,
    count: u8,
) {
    for k in 0..u16::from(count) {
        let v = match inputs.get(usize::from(slot) + usize::from(k)) {
            Some(v) => *v,
            None => Lane16::zero(),
        };
        if let Some(d) = regs.get_mut(usize::from(dst.wrapping_add(k))) {
            *d = v;
        }
    }
}

#[inline(never)]
fn store_output_one(out: &mut Lane16, value: &Lane16, active: &Lane16, all_active: bool) {
    for_quads!(q, {
        out.0[q] = if all_active {
            value.0[q]
        } else {
            Lane4::select(active.0[q], value.0[q], out.0[q])
        };
    });
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn vec_store_output(
    regs: &[Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    src: u16,
    slot: u16,
    count: u8,
) -> bool {
    let count_i = usize::from(count);
    if count_i == 0 {
        return true;
    }
    let src_i = usize::from(src);
    let Some(src_end) = src_i.checked_add(count_i) else {
        return false;
    };
    if src_end > regs.len() || src_end > 0x1_0000 {
        return false;
    }
    let Some(src_win) = regs.get(src_i..src_end) else {
        return false;
    };
    let slot_i = usize::from(slot);
    if fragment {
        let Some(frag) = outs.frag.as_mut() else {
            return true;
        };
        let flat: &mut [Lane16] = frag.as_flattened_mut();
        let limit = (MAX_OUTS * 4).min(flat.len());
        if slot_i >= limit {
            return true;
        }
        let n = count_i.min(limit - slot_i);
        let Some(src_part) = src_win.get(..n) else {
            return false;
        };
        let Some(out_part) = flat.get_mut(slot_i..slot_i + n) else {
            return false;
        };
        for (out, value) in out_part.iter_mut().zip(src_part) {
            store_output_one(out, value, active, all_active);
        }
        true
    } else {
        let Some(v_out) = outs.vert.as_mut() else {
            return true;
        };
        let v_out: &mut [Lane16] = v_out;
        let n = count_i.min(v_out.len().saturating_sub(slot_i));
        if n == 0 {
            return true;
        }
        let Some(src_part) = src_win.get(..n) else {
            return false;
        };
        for (out, value) in v_out.iter_mut().skip(slot_i).take(n).zip(src_part) {
            vec_mov_one(out, value);
        }
        true
    }
}

/// One register of the checked store-output loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn vec_store_output_step(
    regs: &[Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    flags: u32,
    src_slot: u32,
) {
    let k = (flags & 0xff) as u16;
    let all_active = flags & 0x100 != 0;
    let fragment = flags & 0x200 != 0;
    let value = rd(regs, (src_slot as u16).wrapping_add(k));
    let slot = usize::from((src_slot >> 16) as u16) + usize::from(k);
    if fragment {
        if slot < MAX_OUTS * 4 {
            if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
                let old = out[slot % 4];
                let next = if all_active {
                    value
                } else {
                    Lane16::select(*active, value, old)
                };
                out[slot % 4] = next;
            }
        }
    } else if let Some(v_out) = outs.vert.as_mut() {
        if let Some(out) = v_out.get_mut(slot) {
            *out = value;
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn vec_store_output_checked(
    regs: &mut [Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    src: u16,
    slot: u16,
    count: u8,
) {
    let src_slot = u32::from(src) | (u32::from(slot) << 16);
    let flags = (if all_active { 0x100 } else { 0 }) | (if fragment { 0x200 } else { 0 });
    for k in 0..u16::from(count) {
        vec_store_output_step(regs, outs, active, flags | u32::from(k), src_slot);
    }
}
