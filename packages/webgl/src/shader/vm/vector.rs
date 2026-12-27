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

/// One quad of an optional source register: an absent source reads the destination in place.
#[inline(always)]
fn q_or(src: Option<&Lane16>, d: &Lane16, q: usize) -> Lane4 {
    match src {
        Some(v) => v.0[q],
        None => d.0[q],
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
        d.0[q] = bin_apply4(op, q_or(a, d, q), q_or(b, d, q));
    });
}

#[inline(never)]
fn vec_bin_s_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, s: &Lane16) {
    for_quads!(q, {
        d.0[q] = bin_apply4(op, q_or(a, d, q), s.0[q]);
    });
}

#[inline(never)]
fn vec_un_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = un_apply4(op, q_or(src, d, q));
    });
}

#[inline(never)]
fn vec_un_math_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            d.0[q] = un_apply4(op, q_or(src, d, q));
        }
    });
}

#[inline(never)]
fn vec_fmadd_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = q_or(a, d, q).mul_add(s.0[q], q_or(c, d, q));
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
        let v = q_or(a, d, q).mul_add(s.0[q], q_or(c, d, q));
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
        d.0[q] = q_or(a, d, q).mul_add(q_or(b, d, q), q_or(c, d, q));
    });
}

#[inline(never)]
fn vec_fmsub_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = q_or(a, d, q).mul_sub(s.0[q], q_or(c, d, q));
    });
}

#[inline(never)]
fn vec_select_one(d: &mut Lane16, cond: &Lane16, t: Option<&Lane16>, f: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = Lane4::select(cond.0[q], q_or(t, d, q), q_or(f, d, q));
    });
}

#[inline(never)]
fn vec_mix_s_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, t: &Lane16) {
    for_quads!(q, {
        let av = q_or(a, d, q);
        d.0[q] = q_or(b, d, q).sub(av).mul_add(t.0[q], av);
    });
}

#[inline(never)]
fn vec_clamp_s_one(d: &mut Lane16, src: Option<&Lane16>, lo: &Lane16, hi: &Lane16) {
    for_quads!(q, {
        d.0[q] = q_or(src, d, q).max(lo.0[q]).min(hi.0[q]);
    });
}

/// Splits `regs` into the destination window of `count` registers and the read-only windows
/// around it, then runs `f` for every destination register with its optional source registers.
/// A source that starts at `dst` is `None`, so the kernel reads the destination register in
/// place; a window that straddles the destination rejects the split and keeps the checked path.
#[inline(always)]
fn vec_map<'a, const N: usize>(
    split: DstSplit<'a>,
    srcs: [u16; N],
    mut f: impl FnMut(&mut Lane16, [Option<&Lane16>; N]),
) -> Option<()> {
    let len = split.dst.len();
    let dst_i = split.dst_start;
    let mut iters: [Option<core::slice::Iter<'a, Lane16>>; N] = [const { None }; N];
    for (slot, reg) in iters.iter_mut().zip(srcs) {
        if usize::from(reg) != dst_i {
            *slot = Some(split.pick(usize::from(reg), len)?.iter());
        }
    }
    for d in split.dst.iter_mut() {
        let mut vals: [Option<&'a Lane16>; N] = [None; N];
        for (v, it) in vals.iter_mut().zip(iters.iter_mut()) {
            *v = it.as_mut().and_then(|it| it.next());
        }
        f(d, vals);
    }
    Some(())
}

/// Splits the destination window and runs `f` over it, returning `false` when a register window
/// does not fit and the caller keeps the checked path.
#[inline(always)]
fn vec_fast<const N: usize>(
    regs: &mut [Lane16],
    dst: u16,
    srcs: [u16; N],
    count: u8,
    f: impl FnMut(&mut Lane16, [Option<&Lane16>; N]),
) -> bool {
    DstSplit::new(regs, dst, usize::from(count))
        .is_some_and(|split| vec_map(split, srcs, f).is_some())
}

/// `vec_fast` for a kernel with one scalar register operand: the scalar is picked from the same
/// split, so a scalar inside the destination window keeps the checked path.
#[inline(always)]
fn vec_fast_s<const N: usize>(
    regs: &mut [Lane16],
    dst: u16,
    srcs: [u16; N],
    scalar: u16,
    count: u8,
    mut f: impl FnMut(&mut Lane16, [Option<&Lane16>; N], &Lane16),
) -> bool {
    let Some(split) = DstSplit::new(regs, dst, usize::from(count)) else {
        return false;
    };
    let Some(s_ref) = split.pick(usize::from(scalar), 1).and_then(|w| w.first()) else {
        return false;
    };
    vec_map(split, srcs, |d, w| f(d, w, s_ref)).is_some()
}

/// Splits a `Lane16` snapshot into the eight GPR halves a checked step call takes, so the
/// caller's loop keeps no vector live across its stack check.
#[inline(always)]
fn lane16_halves(v: &Lane16) -> [u64; 8] {
    let (a0, a1) = lane4_halves(v.0[0]);
    let (a2, a3) = lane4_halves(v.0[1]);
    let (a4, a5) = lane4_halves(v.0[2]);
    let (a6, a7) = lane4_halves(v.0[3]);
    [a0, a1, a2, a3, a4, a5, a6, a7]
}

/// Rebuilds a scalar snapshot from the eight GPR halves of a checked step call.
#[inline(always)]
fn lane16_from_halves(h: [u64; 8]) -> Lane16 {
    Lane16([
        lane4_from_halves(h[0], h[1]),
        lane4_from_halves(h[2], h[3]),
        lane4_from_halves(h[4], h[5]),
        lane4_from_halves(h[6], h[7]),
    ])
}

/// One quad from four lane bit patterns, for a checked step that carries a quad in GPRs.
#[inline(always)]
fn lane4_from_bits(b: [u32; 4]) -> Lane4 {
    Lane4::from_f32s(
        f32::from_bits(b[0]),
        f32::from_bits(b[1]),
        f32::from_bits(b[2]),
        f32::from_bits(b[3]),
    )
}

/// Operand kind of a checked scalar-op step.
const STEP_FMADD_S: u32 = 0;
const STEP_FMSUB_S: u32 = 1;
const STEP_SELECT: u32 = 2;
const STEP_MIX_S: u32 = 3;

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
    let sv = lane16_from_halves([s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h]);
    let v = bin_apply(op, rd(regs, a.wrapping_add(k)), sv);
    wr(regs, dst.wrapping_add(k), v);
}

/// One register of a checked scalar-op loop. The scalar snapshot crosses in eight GPR halves,
/// so the caller's loop keeps no vector live across its stack check.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_scalar_step(
    regs: &mut [Lane16],
    kind: u32,
    dst: u16,
    a: u16,
    b: u16,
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
    let sv = lane16_from_halves([s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h]);
    let av = rd(regs, a.wrapping_add(k));
    let bv = rd(regs, b.wrapping_add(k));
    let v = match kind {
        STEP_FMADD_S => av.mul_add(sv, bv),
        STEP_FMSUB_S => av.mul_sub(sv, bv),
        STEP_SELECT => Lane16::select(sv, av, bv),
        // `STEP_MIX_S` and any future kind: `mix(a, b, t) = (b - a) * t + a`.
        _ => bv.sub(av).mul_add(sv, av),
    };
    wr(regs, dst.wrapping_add(k), v);
}

#[inline(always)]
fn try_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 || dst == src {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_win = split.pick(usize::from(src), count_i)?;
    for (d, v) in split.dst.iter_mut().zip(src_win) {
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
fn exec_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) {
    if try_vec_mov(regs, dst, src, count).is_none() {
        vec_mov_checked(regs, dst, src, count);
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

#[inline(never)]
fn exec_vec_bin(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, count: u8) {
    if !vec_fast(regs, dst, [a, b], count, |d, w| {
        vec_bin_one(op, d, w[0], w[1])
    }) {
        vec_bin_checked(regs, op, dst, a, b, count);
    }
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
    if !vec_fast_s(regs, dst, [a], s, count, |d, w, sv| {
        vec_bin_s_one(op, d, w[0], sv)
    }) {
        vec_bin_s_checked(regs, op, dst, a, s, count);
    }
}

#[cold]
#[inline(never)]
fn vec_bin_s_checked(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, s: u16, count: u8) {
    let [h0, h1, h2, h3, h4, h5, h6, h7] = lane16_halves(&rd(regs, s));
    for k in 0..u16::from(count) {
        vec_bin_s_step(regs, op, dst, a, k, h0, h1, h2, h3, h4, h5, h6, h7);
    }
}

#[inline(never)]
fn exec_vec_un(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) {
    if !vec_fast(regs, dst, [src], count, |d, w| vec_un_one(op, d, w[0])) {
        vec_un_checked(regs, op, dst, src, count);
    }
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
    if !vec_fast(regs, dst, [src], count, |d, w| {
        vec_un_math_one(op, d, w[0], active)
    }) {
        vec_un_math_checked(regs, op, count, dst, src, active);
    }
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
    if !vec_fast_s(regs, dst, [a, c], s, count, |d, w, sv| {
        vec_fmadd_s_one(d, w[0], sv, w[1])
    }) {
        vec_fmadd_s_checked(regs, dst, a, s, c, count);
    }
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn vec_fmadd_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let [h0, h1, h2, h3, h4, h5, h6, h7] = lane16_halves(&rd(regs, s));
    for k in 0..u16::from(count) {
        vec_scalar_step(regs, STEP_FMADD_S, dst, a, c, k, h0, h1, h2, h3, h4, h5, h6, h7);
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
    let ok = vec_fast_s(regs, dst, [a, c], s, count, |d, w, sv| {
        vec_masked_fmadd_s_one(d, w[0], sv, w[1], active, all_active)
    });
    if !ok {
        vec_masked_fmadd_s_checked(regs, dst, a, s, c, count, active, all_active);
    }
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
    let sv = lane4_from_bits([s0, s1, s2, s3]);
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
    let ok = vec_fast(regs, dst, [a, b, c], count, |d, w| {
        vec_fmadd_one(d, w[0], w[1], w[2])
    });
    if !ok {
        vec_fmadd_checked(regs, dst, a, b, c, count);
    }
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
    if !vec_fast_s(regs, dst, [a, c], s, count, |d, w, sv| {
        vec_fmsub_s_one(d, w[0], sv, w[1])
    }) {
        vec_fmsub_s_checked(regs, dst, a, s, c, count);
    }
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn vec_fmsub_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let [h0, h1, h2, h3, h4, h5, h6, h7] = lane16_halves(&rd(regs, s));
    for k in 0..u16::from(count) {
        vec_scalar_step(regs, STEP_FMSUB_S, dst, a, c, k, h0, h1, h2, h3, h4, h5, h6, h7);
    }
}

#[inline(never)]
fn exec_vec_select(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    let ok = DstSplit::new(regs, dst, usize::from(count)).and_then(|split| {
        let cond_ref = mask_from_nonzero(*split.pick(usize::from(cond), 1)?.first()?);
        vec_map(split, [t, f], |d, w| {
            vec_select_one(d, &cond_ref, w[0], w[1])
        })
    });
    if ok.is_none() {
        vec_select_checked(regs, dst, cond, t, f, count);
    }
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn vec_select_checked(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    let [h0, h1, h2, h3, h4, h5, h6, h7] = lane16_halves(&mask_from_nonzero(rd(regs, cond)));
    for k in 0..u16::from(count) {
        vec_scalar_step(regs, STEP_SELECT, dst, t, f, k, h0, h1, h2, h3, h4, h5, h6, h7);
    }
}

#[inline(never)]
fn exec_vec_mix_s(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    let ok = vec_fast_s(regs, dst, [a, b], t, count, |d, w, sv| {
        vec_mix_s_one(d, w[0], w[1], sv)
    });
    if !ok {
        vec_mix_s_checked(regs, dst, a, b, t, count);
    }
}

#[cold]
#[inline(never)]
#[rustfmt::skip]
fn vec_mix_s_checked(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    let [h0, h1, h2, h3, h4, h5, h6, h7] = lane16_halves(&rd(regs, t));
    for k in 0..u16::from(count) {
        vec_scalar_step(regs, STEP_MIX_S, dst, a, b, k, h0, h1, h2, h3, h4, h5, h6, h7);
    }
}

#[inline(never)]
fn exec_vec_clamp_s(regs: &mut [Lane16], dst: u16, src: u16, lo: u16, hi: u16, count: u8) {
    let ok = DstSplit::new(regs, dst, usize::from(count)).and_then(|split| {
        let lo_ref = split.pick(usize::from(lo), 1)?.first()?;
        let hi_ref = split.pick(usize::from(hi), 1)?.first()?;
        vec_map(split, [src], |d, w| {
            vec_clamp_s_one(d, w[0], lo_ref, hi_ref)
        })
    });
    if ok.is_none() {
        vec_clamp_s_checked(regs, dst, src, lo, hi, count);
    }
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
    let lov = lane4_from_bits([lo0, lo1, lo2, lo3]);
    let hiv = lane4_from_bits([hi0, hi1, hi2, hi3]);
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
        } => exec_vec_fmadd_s(regs, dst, a, s, c, count),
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
        } => exec_vec_fmadd(regs, dst, a, b, c, count),
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => exec_vec_fmsub_s(regs, dst, a, s, c, count),
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => exec_vec_select(regs, dst, cond, t, f, count),
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => exec_vec_mix_s(regs, dst, a, b, t, count),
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
