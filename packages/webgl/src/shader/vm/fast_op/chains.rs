// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    activate, cross3_lanes, exec_vec_op, mask_from_nonzero, push_depth, reflect3_lanes,
    scale_deriv, smoothstep_lanes, st, st_set, FastRegs, LaneMasks, RegFile, FAST_REG_CAP,
};
use super::math_ops::{cmp_mask_byte, dot3};
use super::{FastOp, Tag};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{Op, VecBinOp};

/// `MulMulAddExitVecBin2`: the squared components, dot product and updated pair stay in
/// registers, returning target, `sp` and `all_active` packed like `exec_sub_mul_masked_add_chain`.
#[inline(never)]
pub(super) fn exec_mul_mul_add_exit_vec_bin2(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
) -> u64 {
    let sq = regs[usize::from(op.b())];
    let t = sq.mul(sq);
    regs[usize::from(op.a())] = t;
    let ds = regs[usize::from(op.b().wrapping_add(1))];
    let dot = ds.mul_add(ds, t);
    let leaving = masks
        .active
        .and(cmp_mask_byte(op.e(), dot, regs[usize::from(op.c())]));
    let still = regs[usize::from(op.d())].andnot(leaving);
    regs[usize::from(op.d())] = still;
    let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
    let next_active = activate(next, masks.retired, all_alive);
    let mut sp = sp;
    push_depth(&mut sp);
    st_set(&mut masks.stack, sp, next);
    let any = next_active.mask_any();
    let all_active = any && next_active.mask_all();
    masks.active = next_active;
    let ra_next = usize::from(op.a().wrapping_add(1));
    let mut target = u32::MAX;
    if !any {
        regs[ra_next] = dot;
        target = u32::from(op.imm());
    } else {
        regs[ra_next] = ds.mul(ds);
    }
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// Three scalar `Mul`s where the second uses the first result and the third squares the second:
/// each intermediate stays in a register and only the surviving destinations are stored.
#[inline(never)]
pub(super) fn exec_mul_chain3(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
) {
    let (a1, b1, c1) = (op1.a(), op1.b(), op1.c());
    let (a2, b2, c2) = (op2.a(), op2.b(), op2.c());
    let a3 = op3.a();
    let v1 = {
        let b = regs[usize::from(b1)];
        let c = if c1 == b1 { b } else { regs[usize::from(c1)] };
        b.mul(c)
    };
    if a1 != a2 && a1 != a3 {
        regs[usize::from(a1)] = v1;
    }
    let b = if b2 == a1 { v1 } else { regs[usize::from(b2)] };
    let c = if c2 == b2 {
        b
    } else if c2 == a1 {
        v1
    } else {
        regs[usize::from(c2)]
    };
    let v2 = b.mul(c);
    if a2 != a3 {
        regs[usize::from(a2)] = v2;
    }
    regs[usize::from(a3)] = v2.mul(v2);
}

/// Two-lane vector subtract plus the scalar third component and `Norm3`: the differences stay
/// in locals for the normalization, and the intermediate vector registers are still written.
#[inline(never)]
pub(super) fn exec_vec3_sub_norm3(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let base = op.b();
    let src1 = op.c();
    let src2 = op.d();
    let sub_a = op.e();
    let sub_b = op.imm() as u8;
    let is_s = op.imm() & 0x100 != 0;
    let z = regs[usize::from(sub_a)].sub(regs[usize::from(sub_b)]);
    regs[usize::from(base.wrapping_add(2))] = z;
    let s1 = usize::from(src1);
    let s2 = usize::from(src2);
    let (x0, x1) = if is_s {
        let s = regs[s2];
        (s.sub(regs[s1]), s.sub(regs[s1.wrapping_add(1)]))
    } else {
        (
            regs[s1].sub(regs[s2]),
            regs[s1.wrapping_add(1)].sub(regs[s2.wrapping_add(1)]),
        )
    };
    regs[usize::from(base)] = x0;
    regs[usize::from(base.wrapping_add(1))] = x1;
    let dst = op.a();
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    let zreg = usize::from(base.wrapping_add(2));
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let (x, y, zz) = (x0.0[q], x1.0[q], regs[zreg].0[q]);
            let d = x.mul(x).add(y.mul(y)).add(zz.mul(zz));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs[o0].0[q] = x.mul(inv);
            regs[o1].0[q] = y.mul(inv);
            regs[o2].0[q] = zz.mul(inv);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// Three chained `SubMulAddFast` bilinear-mix steps: the shared temporary subtract and the two
/// intermediate mixes stay in registers, and the second/third op words supply their operands.
#[inline(never)]
pub(super) fn exec_sub_mul_add_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
) {
    let (a0, b0, c0, d0, e0) = (op1.a(), op1.b(), op1.c(), op1.d(), op1.e());
    let (a1, b1, c1, d1, e1) = (op2.a(), op2.b(), op2.c(), op2.d(), op2.e());
    let (a2, b2, c2, d2, e2) = (op3.a(), op3.b(), op3.c(), op3.d(), op3.e());
    let t1 = regs[usize::from(b0)].sub(regs[usize::from(c0)]);
    let v1 = t1.mul_add(regs[usize::from(e0)], regs[usize::from(c0)]);
    let t2 = regs[usize::from(b1)].sub(regs[usize::from(c1)]);
    let v2 = t2.mul_add(regs[usize::from(e1)], regs[usize::from(c1)]);
    let pick = |r: u8, regs: &[Lane16; FAST_REG_CAP]| -> Lane16 {
        if r == d1 {
            v2
        } else if r == a1 {
            t2
        } else if r == d0 {
            v1
        } else if r == a0 {
            t1
        } else {
            regs[usize::from(r)]
        }
    };
    let b = pick(b2, regs);
    let c = pick(c2, regs);
    let e = pick(e2, regs);
    let t3 = b.sub(c);
    let v3 = t3.mul_add(e, c);
    let store_a0 = a0 != d0 && a0 != a1 && a0 != d1 && a0 != a2 && a0 != d2;
    let store_d0 = d0 != a1 && d0 != d1 && d0 != a2 && d0 != d2;
    let store_a1 = a1 != d1 && a1 != a2 && a1 != d2;
    let store_d1 = d1 != a2 && d1 != d2;
    let store_a2 = a2 != d2;
    if store_a0 {
        regs[usize::from(a0)] = t1;
    }
    if store_d0 {
        regs[usize::from(d0)] = v1;
    }
    if store_a1 {
        regs[usize::from(a1)] = t2;
    }
    if store_d1 {
        regs[usize::from(d1)] = v2;
    }
    if store_a2 {
        regs[usize::from(a2)] = t3;
    }
    regs[usize::from(d2)] = v3;
}

/// `VecBin Mul` square, `VecBinSMulSub` smooth term and `VecBin Mul` result over the same
/// register window: the square and subtract result stay in locals instead of round-tripping.
#[inline(never)]
pub(super) fn exec_vec_bin_smooth_u_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
) {
    let mut regs = FastRegs(regs);
    let count = op1.d();
    let src = u16::from(op1.b());
    let dst_f2 = u16::from(op1.a());
    let dst_t = u16::from(op2.a());
    let dst_v = u16::from(op2.d());
    let dst_u = u16::from(op3.a());
    let s1 = regs.rd(u16::from(op2.c()));
    let s2 = regs.rd(u16::from(op2.e()));
    let rev = op2.imm() & 0x100 != 0;
    let write_f2 = dst_f2 != dst_u;
    let write_t = dst_t != dst_v && dst_t != dst_u;
    let write_v = dst_v != dst_u;
    macro_rules! step {
        ($i:expr) => {{
            let i = $i;
            let f = regs.rd(src + i);
            let f2 = f.mul(f);
            if write_f2 {
                regs.wr(dst_f2 + i, f2);
            }
            let t = f.mul(s1);
            if write_t {
                regs.wr(dst_t + i, t);
            }
            let v = if rev { s2.sub(t) } else { t.sub(s2) };
            if write_v {
                regs.wr(dst_v + i, v);
            }
            regs.wr(dst_u + i, f2.mul(v));
        }};
    }
    // Fusion only emits counts 1..=4.
    if count > 0 {
        let i = 0u16;
        step!(i);
    }
    if count > 1 {
        let i = 1u16;
        step!(i);
    }
    if count > 2 {
        let i = 2u16;
        step!(i);
    }
    if count > 3 {
        let i = 3u16;
        step!(i);
    }
}

/// The Mandelbrot inner-loop chain: `MulMulAddExitVecBin2`, `SubMul` and
/// `MaskedAddMaskedMulAdd`. The mask update runs as four `Lane16` lanes; the continuation
/// runs two quad stages so each keeps six slot offsets and its intermediates in XMM registers,
/// and selects the `SubMul` product when the aliased `ra8` reuses `ra7`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_sub_mul_masked_add_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
    sp: usize,
    all_alive: bool,
) -> u64 {
    let (ra7, rb7, rc7, rd7) = (op1.a(), op1.b(), op1.c(), op1.d());
    let rb7n = rb7.wrapping_add(1);
    let ra7n = ra7.wrapping_add(1);
    let (ra8, rc8, rd8, re8) = (op2.a(), op2.c(), op2.d(), op2.e());
    let op3_c = op3.c();
    let hi = (op3.imm() >> 8) as u8;
    let sq = regs[usize::from(rb7)];
    let ds = regs[usize::from(rb7n)];
    let t = sq.mul(sq);
    let dot = ds.mul_add(ds, t);
    let leaving = masks
        .active
        .and(cmp_mask_byte(op1.e(), dot, regs[usize::from(rc7)]));
    let still = regs[usize::from(rd7)].andnot(leaving);
    regs[usize::from(rd7)] = still;
    let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
    let next_active = activate(next, masks.retired, all_alive);
    let mut sp = sp;
    push_depth(&mut sp);
    st_set(&mut masks.stack, sp, next);
    let any = next_active.mask_any();
    let all_active = any && next_active.mask_all();
    masks.active = next_active;
    let mut target = u32::MAX;
    if !any {
        let sq = regs[usize::from(rb7)];
        let ds = regs[usize::from(rb7n)];
        let t = sq.mul(sq);
        let dot = ds.mul_add(ds, t);
        regs[usize::from(ra7)] = t;
        regs[usize::from(ra7n)] = dot;
        target = u32::from(op1.imm());
    } else {
        let ma_mask = if ra8 == ra7 {
            Lane4::all_ones()
        } else {
            Lane4::zero()
        };
        let mut t8_lanes = Lane16::zero();
        let mut v8_lanes = Lane16::zero();
        macro_rules! stage1 {
            ($q:expr) => {{
                let q = $q;
                let sq = regs[usize::from(rb7)].0[q];
                let ds = regs[usize::from(rb7n)].0[q];
                let ds2 = ds.mul(ds);
                regs[usize::from(rc8)].0[q] = ds2;
                let t8 = sq.mul(sq).sub(ds2);
                regs[usize::from(ra8)].0[q] = t8;
                let v8 = regs[usize::from(re8)].0[q].mul(sq);
                regs[usize::from(rd8)].0[q] = v8;
                t8_lanes.0[q] = t8;
                v8_lanes.0[q] = v8;
            }};
        }
        stage1!(0);
        stage1!(1);
        stage1!(2);
        stage1!(3);
        macro_rules! stage2 {
            ($q:expr) => {{
                let q = $q;
                let sq = regs[usize::from(rb7)].0[q];
                let ds = regs[usize::from(rb7n)].0[q];
                let ma_a = Lane4::select(ma_mask, v8_lanes.0[q], t8_lanes.0[q]);
                let v = ma_a.add(regs[usize::from(op3_c)].0[q]);
                let active = masks.active.0[q];
                regs[usize::from(rb7)].0[q] = Lane4::select(active, v, sq);
                let v2 = v8_lanes.0[q].mul_add(ds, regs[usize::from(hi)].0[q]);
                regs[usize::from(rb7n)].0[q] = Lane4::select(active, v2, ds);
            }};
        }
        stage2!(0);
        stage2!(1);
        stage2!(2);
        stage2!(3);
    }
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// `MaskedMov`/`MaskedSub`/`MaskedMul`/`MaskedMulAdd`/`MaskedClearIf` and `Step`, outlined so the
/// hot dispatch loop carries no masked read-modify-write body or extra live lanes.
#[inline(never)]
pub(super) fn exec_masked_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let mut regs = FastRegs(regs);
    match op.tag() {
        Tag::Step => {
            let v = regs
                .rd(op.rc())
                .ge(regs.rd(op.rb()))
                .and(Lane16::splat_f32(1.0));
            regs.wr(op.ra(), v);
        }
        Tag::MaskedMov => {
            let v = regs.rd(op.rb());
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMov2 => {
            let v1 = regs.rd(op.rb());
            let v2 = regs.rd(op.rd());
            let old1 = regs.rd(op.ra());
            let old2 = regs.rd(op.rc());
            let o1 = if all_active {
                v1
            } else {
                Lane16::select(*active, v1, old1)
            };
            let o2 = if all_active {
                v2
            } else {
                Lane16::select(*active, v2, old2)
            };
            regs.wr(op.ra(), o1);
            regs.wr(op.rc(), o2);
        }
        Tag::MaskedSub => {
            let v = regs.rd(op.rb()).sub(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMul => {
            let v = regs.rd(op.rb()).mul(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMulAdd => {
            let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedClearIf => {
            let mask = (*active).and(mask_from_nonzero(regs.rd(op.rb())));
            let old = regs.rd(op.ra());
            regs.wr(op.ra(), old.andnot(mask));
        }
        _ => {}
    }
}

/// `DfDx`, `DfDy` and `Fwidth`, including the fused `Fwidth`+`Max`: one derivative op on the
/// fixed register file, outlined so `run` carries no derivative body or `deriv_scale` constant.
/// The scale crosses the ABI as bits so LLVM's argument promotion keeps it in a GPR instead of
/// an XMM register that `run` would spill across calls.
#[inline(never)]
pub(super) fn exec_deriv_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    op: FastOp,
    deriv_scale_bits: u32,
) {
    let src = regs[usize::from(op.b())];
    let v = match op.c() {
        0 => src.dfdx(),
        1 => src.dfdy(),
        _ => src.fwidth(),
    };
    let d = scale_deriv(v, f32::from_bits(deriv_scale_bits));
    regs[usize::from(op.a())] = d;
    if op.imm() != 0 {
        let other = regs[usize::from(op.e())];
        regs[usize::from(op.d())] = d.max(other);
    }
}

/// `Abs`, outlined so `run` carries no `abs` mask constant across its dispatch table.
#[inline(never)]
pub(super) fn exec_abs_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let v = regs[usize::from(op.b())].abs();
    regs[usize::from(op.a())] = v;
}

/// `Fract`, outlined so `run` carries no fract-cap constant across its dispatch table.
#[inline(never)]
pub(super) fn exec_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let v = regs[usize::from(op.b())].fract();
    regs[usize::from(op.a())] = v;
}

/// `Smoothstep` for the one-register form (`count == 1`) the optimizer emits: four quads of
/// `t = clamp((x - e0) * inv, 0, 1)` and `t * t * (3 - 2 * t)`, bit-identical to
/// `smoothstep_one`. Per-quad loads and stores keep no vector live across the quad loop.
#[inline(always)]
fn smoothstep_fixed_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let (dst_i, x_i, e0_i, e1_i) = (
        usize::from(op.a()),
        usize::from(op.b()),
        usize::from(op.c()),
        usize::from(op.d()),
    );
    let precomputed = op.imm() as u8 & 0b1000 != 0;
    let zero = Lane4::splat_f32(0.0);
    let one = Lane4::splat_f32(1.0);
    let two = Lane4::splat_f32(2.0);
    let three = Lane4::splat_f32(3.0);
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let num = regs[x_i].0[q].sub(regs[e0_i].0[q]);
            let raw = if precomputed {
                num.mul(regs[e1_i].0[q])
            } else {
                num.div(regs[e1_i].0[q].sub(regs[e0_i].0[q]))
            };
            let t = raw.max(zero).min(one);
            regs[dst_i].0[q] = t.mul(t).mul(three.sub(two.mul(t)));
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// `Cross3`, `Reflect3` and `Smoothstep`: the three-lane vector ops, outlined so `run` carries
/// no three-register live set across the dispatch loop.
#[inline(never)]
pub(super) fn exec_vec3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Cross3 => {
            let (a, b) = (op.b(), op.c());
            cross3_lanes(&mut regs[..], op.ra(), u16::from(a), u16::from(b));
        }
        Tag::Reflect3 => {
            let (i, n) = (op.b(), op.c());
            reflect3_lanes(&mut regs[..], op.ra(), u16::from(i), u16::from(n));
        }
        Tag::Smoothstep => {
            if op.e() == 1 {
                smoothstep_fixed_fast(regs, op);
                return;
            }
            let (x, e0, e1) = (op.b(), op.c(), op.d());
            smoothstep_lanes(
                &mut regs[..],
                op.ra(),
                u16::from(x),
                u16::from(e0),
                u16::from(e1),
                op.e(),
                op.imm() as u8,
            );
        }
        _ => {}
    }
}

/// `Norm3`: three lane registers normalized one quad at a time, outlined so `run` keeps its
/// XMM registers free for the scalar ALU loop.
#[inline(never)]
pub(super) fn exec_norm3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let src = op.b();
    let dst = op.a();
    let (s0, s1, s2) = (
        usize::from(src),
        usize::from(src.wrapping_add(1)),
        usize::from(src.wrapping_add(2)),
    );
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let (x, y, z) = (regs[s0].0[q], regs[s1].0[q], regs[s2].0[q]);
            let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs[o0].0[q] = x.mul(inv);
            regs[o1].0[q] = y.mul(inv);
            regs[o2].0[q] = z.mul(inv);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// Three-lane `VecBin` add/sub followed by `Norm3`: one 2x2 quad at a time keeps the differences
/// and `inv` in three XMM registers. Fusion only emits this tag for a `VecBin` whose windows fit
/// the fixed file, so the single hoisted check proves the source/destination offsets; `dst_norm`
/// keeps byte-wrapped slots because `Norm3` encodes no window check.
#[inline(never)]
pub(super) fn exec_vec_bin_norm3(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let dst_norm = op.a();
    let dst_vec = usize::from(op.b());
    let src_a = usize::from(op.c());
    let src_b = usize::from(op.d());
    let is_add = op.e() == VecBinOp::Add as u8;
    if src_a + 2 >= FAST_REG_CAP || src_b + 2 >= FAST_REG_CAP || dst_vec + 2 >= FAST_REG_CAP {
        return;
    }
    let n0 = usize::from(dst_norm);
    let n1 = usize::from(dst_norm.wrapping_add(1));
    let n2 = usize::from(dst_norm.wrapping_add(2));
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let (a0, a1, a2) = (regs[src_a].0[q], regs[src_a + 1].0[q], regs[src_a + 2].0[q]);
            let (b0, b1, b2) = (regs[src_b].0[q], regs[src_b + 1].0[q], regs[src_b + 2].0[q]);
            let (x, y, z) = if is_add {
                (a0.add(b0), a1.add(b1), a2.add(b2))
            } else {
                (a0.sub(b0), a1.sub(b1), a2.sub(b2))
            };
            regs[dst_vec].0[q] = x;
            regs[dst_vec + 1].0[q] = y;
            regs[dst_vec + 2].0[q] = z;
            let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs[n0].0[q] = x.mul(inv);
            regs[n1].0[q] = y.mul(inv);
            regs[n2].0[q] = z.mul(inv);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// `Dot3` followed by `Max` of its result: the dot stays in a register for the clamp while its
/// destination is still written for later readers.
#[inline(never)]
pub(super) fn exec_dot3_max(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let dst_max = u16::from(op.a());
    let dst_dot = u16::from(op.b());
    let src_a = u16::from(op.c());
    let src_b = u16::from(op.d());
    let other_reg = u16::from(op.e());
    let dot_is_left = op.imm() & 1 != 0;
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let qb = q as u8;
            let dot = dot3(
                regs.get_q4(src_a, qb),
                regs.get_q4(src_b, qb),
                regs.get_q4(src_a + 1, qb),
                regs.get_q4(src_b + 1, qb),
                regs.get_q4(src_a + 2, qb),
                regs.get_q4(src_b + 2, qb),
            );
            regs.set_q4(dst_dot, qb, dot);
            let other = if other_reg == dst_dot {
                dot
            } else {
                regs.get_q4(other_reg, qb)
            };
            let v = if dot_is_left {
                dot.max(other)
            } else {
                other.max(dot)
            };
            regs.set_q4(dst_max, qb, v);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// The wide vector body for a `VecBin`/`VecUn` opcode with no inline packed arm: unreachable for
/// an encoded program, kept for a future opcode. Both packed arms call this, so `wasm-opt -O3`
/// keeps it outlined and `run` carries no five-argument wide-vector call.
#[inline(never)]
pub(super) fn exec_vec_op_slow(
    regs: &mut [Lane16],
    slow_ops: &[Op],
    pc: usize,
    active: &Lane16,
    all_active: bool,
) {
    if let Some(&original) = slow_ops.get(pc) {
        exec_vec_op(regs, original, active, all_active);
    }
}
