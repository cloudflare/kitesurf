// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{Op, MASK_STACK_DEPTH, MAX_OUTS};

use super::sample::{exec_indexed, exec_sample};
use super::scalar::{
    bit_cast_lane, exec_binary_transcendental, exec_bit_bin, exec_bit_un, exec_bitfield,
    exec_int_bin, exec_int_un, exec_sincos, exec_unary_transcendental, unary_parts,
};
use super::util::{
    activate, cmp_mask, get_q4, loop_cond_mask, mask_from_nonzero, push_depth, rd_lane4, set_q4,
    st, st_set, wr_lane4, DstSplit,
};
use super::vector::{
    vec_load_input, vec_load_input_checked, vec_store_output, vec_store_output_checked,
};
use super::{rd, wr, Ctx, LaneMasks, Outs, RegFile, SliceRegs};

/// Every cold op the fast bytecode escapes to `Tag::Slow` for. One non-generic body shared by
/// both interpreters keeps `wasm-opt -O3` from folding it back into the hot dispatch loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_slow_op(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    op: Op,
) {
    let mut regs = SliceRegs(regs);
    match op {
        Op::LoadBuiltin { dst, id } => {
            if let Some(v) = ctx.builtins.get(usize::from(id)) {
                if let Some(slot) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                    *slot = *v;
                }
            } else if let Some(slot) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                *slot = Lane16::zero();
            }
        }
        Op::LoadInput { dst, slot } => {
            if let Some(v) = ctx.inputs.get(usize::from(slot)) {
                if let Some(out) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                    *out = *v;
                }
            } else if let Some(out) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                *out = Lane16::zero();
            }
        }
        Op::StoreOutput { slot, src } => {
            let value = regs.rd(src);
            if fragment {
                let slot = slot as usize;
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
                if let Some(slot) = v_out.get_mut(slot as usize) {
                    *slot = value;
                }
            }
        }
        Op::VecLoadInput { dst, slot, count } => {
            if !vec_load_input(regs.as_mut_slice(), ctx.inputs, dst, slot, count) {
                vec_load_input_checked(regs.as_mut_slice(), ctx.inputs, dst, slot, count);
            }
        }
        Op::VecStoreOutput { src, slot, count } => {
            if !vec_store_output(
                regs.as_mut_slice(),
                outs,
                active,
                all_active,
                fragment,
                src,
                slot,
                count,
            ) {
                vec_store_output_checked(
                    regs.as_mut_slice(),
                    outs,
                    active,
                    all_active,
                    fragment,
                    src,
                    slot,
                    count,
                );
            }
        }
        Op::LoadUniformIndexed { .. } | Op::LoadRegIndexed { .. } | Op::StoreRegIndexed { .. } => {
            exec_indexed(regs.as_mut_slice(), ctx, active, op);
        }
        Op::Mod { .. }
        | Op::FloorMod { .. }
        | Op::Cross3 { .. }
        | Op::Smoothstep { .. }
        | Op::Reflect3 { .. }
        | Op::Sign { .. }
        | Op::Trunc { .. }
        | Op::Ceil { .. }
        | Op::Round { .. }
        | Op::DfDx { .. }
        | Op::DfDy { .. }
        | Op::Fwidth { .. } => exec_rare_math(regs.as_mut_slice(), op, ctx.deriv_scale),
        Op::BitBin { op: bit, dst, a, b } => {
            exec_bit_bin(regs.as_mut_slice(), bit as u8, dst, a, b);
        }
        Op::BitUn { dst, op: bit, src } => {
            exec_bit_un(regs.as_mut_slice(), bit, dst, src);
        }
        Op::IntBin {
            dst,
            op: int_op,
            a,
            b,
        } => {
            exec_int_bin(&mut regs, int_op, dst, a, b);
        }
        Op::IntUn {
            dst,
            op: int_op,
            src,
        } => {
            exec_int_un(&mut regs, int_op, dst, src);
        }
        Op::BitfieldExtract { .. } | Op::BitfieldInsert { .. } => {
            exec_bitfield(regs.as_mut_slice(), op);
        }
        Op::BitCast { dst, src, kind } => {
            let v = regs.rd(src);
            regs.wr(dst, Lane16::map1(v, |l| bit_cast_lane(l, kind)));
        }
        Op::Sin { .. }
        | Op::Cos { .. }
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
        | Op::Log2 { .. } => {
            if let Some((code, dst, src)) = unary_parts(op) {
                exec_unary_transcendental(&mut regs, code, dst, src, active);
            }
        }
        Op::SinCos {
            dst_sin,
            dst_cos,
            src,
        } => {
            exec_sincos(&mut regs, dst_sin, dst_cos, src, active);
        }
        Op::Pow { dst, a, b } => exec_binary_transcendental(&mut regs, dst, a, b, true, active),
        Op::Atan2 { dst, y, x } => exec_binary_transcendental(&mut regs, dst, y, x, false, active),
        Op::Sample2D { .. }
        | Op::Sample2DLod { .. }
        | Op::SampleCube { .. }
        | Op::TexelFetch2D { .. }
        | Op::TextureSize2D { .. }
        | Op::SampleCubeLod { .. }
        | Op::Sample2DShadow { .. }
        | Op::SampleCubeShadow { .. }
        | Op::Sample2DArrayShadow { .. }
        | Op::Sample2DArray { .. }
        | Op::Sample2DArrayLod { .. }
        | Op::Sample3D { .. }
        | Op::Sample3DLod { .. }
        | Op::TexelFetch2DArray { .. }
        | Op::TexelFetch3D { .. }
        | Op::TextureSize3D { .. } => exec_sample(regs.as_mut_slice(), ctx, active, op),
        _ => {}
    }
}

/// Loop entry, `else`, and early-exit control flow, outlined: each runs once per block, not
/// per lane op. Returns the jump target, `sp` and `all_active` packed into one `u64` (`u32::MAX`
/// target means no branch), so the caller keeps no address-taken flow locals.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_loop_ctl(
    regs: &mut [Lane16],
    op: &Op,
    masks: &mut LaneMasks,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut sp_val = sp;
    let mut all_active = all_active;
    let target = match *op {
        Op::LoopPush { cond, exit } => {
            let next = loop_cond_mask(
                st(&masks.stack, sp_val),
                st(&masks.stack, 0),
                mask_from_nonzero(rd(regs, cond)),
            );
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(exit)
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::LoopLt { a, b, exit } => {
            let next = loop_cond_mask(
                st(&masks.stack, sp_val),
                st(&masks.stack, 0),
                rd(regs, a).lt(rd(regs, b)),
            );
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(exit)
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::MaskElse { skip } => {
            if sp_val > 0 {
                let flipped = st(&masks.stack, sp_val - 1).andnot(st(&masks.stack, sp_val));
                st_set(&mut masks.stack, sp_val, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(skip)
                }
            } else {
                None
            }
        }
        Op::ExitIf { cond, flag, skip } => {
            let leaving = masks.active.and(mask_from_nonzero(rd(regs, cond)));
            let still = rd(regs, flag).andnot(leaving);
            wr(regs, flag, still);
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(skip)
            }
        }
        Op::ExitIfCmp {
            op,
            a,
            b,
            flag,
            skip,
        } => {
            let leaving = masks.active.and(cmp_mask(op, rd(regs, a), rd(regs, b)));
            let still = rd(regs, flag).andnot(leaving);
            wr(regs, flag, still);
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(skip)
            }
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp_val as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// `MaskPush`, `IfCmp`, `MaskPop`, `EndIfExit`, `LoopLtAnd` and `LoopEnd`: the mask-stack ops,
/// outlined so the wide interpreter keeps no lane temporaries or address-taken flow locals.
/// Returns the jump target, `sp` and `all_active` packed into one `u64` (`u32::MAX` target means
/// fall through).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_mask_ctl(
    regs: &mut [Lane16],
    op: &Op,
    masks: &mut LaneMasks,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut sp_val = sp;
    let mut all_active = all_active;
    let target = match *op {
        Op::MaskPush { cond, skip } => {
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(rd(regs, cond)));
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(skip)
            }
        }
        Op::IfCmp {
            op: cmp,
            a,
            b,
            skip,
        } => {
            let next = st(&masks.stack, sp_val).and(cmp_mask(cmp, rd(regs, a), rd(regs, b)));
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(skip)
            }
        }
        Op::MaskPop => {
            if sp_val > 0 {
                sp_val -= 1;
                let parent = st(&masks.stack, sp_val);
                let active = activate(parent, masks.retired, all_alive);
                all_active = active.mask_all();
                masks.active = active;
            }
            None
        }
        Op::EndIfExit { flag, skip } => {
            let active = masks.active;
            let still = rd(regs, flag).andnot(active);
            wr(regs, flag, still);
            let parent = st(&masks.stack, sp_val.saturating_sub(1));
            let next = parent.and(mask_from_nonzero(still));
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(skip)
            }
        }
        Op::LoopLtAnd { a, b, flag, exit } => {
            let cond = rd(regs, a)
                .lt(rd(regs, b))
                .and(mask_from_nonzero(rd(regs, flag)));
            let next = loop_cond_mask(st(&masks.stack, sp_val), st(&masks.stack, 0), cond);
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(exit)
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::LoopEnd { target } => {
            if sp_val > 0 {
                sp_val -= 1;
                let parent = st(&masks.stack, sp_val);
                let active = activate(parent, masks.retired, all_alive);
                all_active = active.mask_all();
                masks.active = active;
            }
            Some(target)
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp_val as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// Rare math and derivative ops, outlined for the same reason as the transcendentals.
#[cold]
#[inline(never)]
pub(super) fn exec_rare_math(regs: &mut [Lane16], op: Op, deriv_scale: f32) {
    match op {
        Op::Mod { dst, a, b } => {
            let (av, bv) = (rd(regs, a), rd(regs, b));
            wr(regs, dst, av.sub(bv.mul(av.div(bv).trunc())));
        }
        Op::FloorMod { dst, a, b } => {
            let (av, bv) = (rd(regs, a), rd(regs, b));
            wr(regs, dst, av.sub(bv.mul(av.div(bv).floor())));
        }
        Op::Cross3 { dst, a, b } => cross3_lanes(regs, dst, a, b),
        Op::Smoothstep {
            dst,
            x,
            e0,
            e1,
            count,
            flags,
        } => {
            smoothstep_lanes(regs, dst, x, e0, e1, count, flags);
        }
        Op::Reflect3 { dst, i, n } => reflect3_lanes(regs, dst, i, n),
        Op::Sign { dst, src } => wr(regs, dst, rd(regs, src).sign()),
        Op::Trunc { dst, src } => wr(regs, dst, rd(regs, src).trunc()),
        Op::Ceil { dst, src } => wr(regs, dst, rd(regs, src).ceil()),
        Op::Round { dst, src } => wr(regs, dst, rd(regs, src).round()),
        Op::DfDx { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).dfdx(), deriv_scale)),
        Op::DfDy { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).dfdy(), deriv_scale)),
        Op::Fwidth { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).fwidth(), deriv_scale)),
        _ => {}
    }
}

/// Adjacent lanes of a `4x4` super-quad are two pixels apart, so their difference is twice
/// the per-pixel derivative; `0.5` halves it back and the tight packings keep `1.0`.
#[inline(always)]
pub(super) fn scale_deriv(v: Lane16, deriv_scale: f32) -> Lane16 {
    if deriv_scale == 1.0 {
        v
    } else {
        v.mul(Lane16::splat_f32(deriv_scale))
    }
}

/// Lane state a cold helper hands back, so `run` never takes `&mut` of the live/retired masks:
/// an address-taken local would be initialized on the shadow stack per call.
pub(super) struct LaneUpdate {
    pub(super) retired: Lane16,
    pub(super) discarded: Lane16,
    pub(super) active: Lane16,
    pub(super) all_alive: bool,
    pub(super) all_active: bool,
}

/// `cross(a, b)` over three contiguous registers, one quad at a time so no vectors spill.
#[inline(never)]
pub(super) fn cross3_lanes(regs: &mut [Lane16], dst: u16, a: u16, b: u16) {
    let (a0_i, a1_i, a2_i) = (a, a.wrapping_add(1), a.wrapping_add(2));
    let (b0_i, b1_i, b2_i) = (b, b.wrapping_add(1), b.wrapping_add(2));
    let (d0_i, d1_i, d2_i) = (dst, dst.wrapping_add(1), dst.wrapping_add(2));
    for_quads!(q, {
        let (a0, a1, a2) = (
            rd_lane4(regs, a0_i, q),
            rd_lane4(regs, a1_i, q),
            rd_lane4(regs, a2_i, q),
        );
        let (b0, b1, b2) = (
            rd_lane4(regs, b0_i, q),
            rd_lane4(regs, b1_i, q),
            rd_lane4(regs, b2_i, q),
        );
        let o0 = a1.mul(b2).sub(a2.mul(b1));
        let o1 = a2.mul(b0).sub(a0.mul(b2));
        let o2 = a0.mul(b1).sub(a1.mul(b0));
        wr_lane4(regs, d0_i, q, o0);
        wr_lane4(regs, d1_i, q, o1);
        wr_lane4(regs, d2_i, q, o2);
    });
}

/// `reflect(i, n)` for two contiguous vec3s: `i - 2 * dot(n, i) * n`, `dot3`'s exact order.
#[inline(never)]
pub(super) fn reflect3_lanes(regs: &mut [Lane16], dst: u16, i: u16, n: u16) {
    let (i0_i, i1_i, i2_i) = (i, i.wrapping_add(1), i.wrapping_add(2));
    let (n0_i, n1_i, n2_i) = (n, n.wrapping_add(1), n.wrapping_add(2));
    let (d0_i, d1_i, d2_i) = (dst, dst.wrapping_add(1), dst.wrapping_add(2));
    for_quads!(q, {
        let (i0, i1, i2) = (
            rd_lane4(regs, i0_i, q),
            rd_lane4(regs, i1_i, q),
            rd_lane4(regs, i2_i, q),
        );
        let (n0, n1, n2) = (
            rd_lane4(regs, n0_i, q),
            rd_lane4(regs, n1_i, q),
            rd_lane4(regs, n2_i, q),
        );
        let s = Lane4::splat_f32(2.0).mul(n0.mul(i0).add(n1.mul(i1)).add(n2.mul(i2)));
        let o0 = i0.sub(s.mul(n0));
        let o1 = i1.sub(s.mul(n1));
        let o2 = i2.sub(s.mul(n2));
        wr_lane4(regs, d0_i, q, o0);
        wr_lane4(regs, d1_i, q, o1);
        wr_lane4(regs, d2_i, q, o2);
    });
}

enum LaneSrcIter<'a> {
    Fixed(core::iter::RepeatN<&'a Lane16>),
    Seq(core::slice::Iter<'a, Lane16>),
}

impl<'a> Iterator for LaneSrcIter<'a> {
    type Item = &'a Lane16;

    fn next(&mut self) -> Option<&'a Lane16> {
        match self {
            Self::Fixed(it) => it.next(),
            Self::Seq(it) => it.next(),
        }
    }
}

#[inline(never)]
fn smoothstep_one(d: &mut Lane16, x: &Lane16, e0: &Lane16, e1: &Lane16, precomputed: bool) {
    for_quads!(q, {
        let num = x.0[q].sub(e0.0[q]);
        let raw = if precomputed {
            num.mul(e1.0[q])
        } else {
            num.div(e1.0[q].sub(e0.0[q]))
        };
        let t = raw.max(Lane4::splat_f32(0.0)).min(Lane4::splat_f32(1.0));
        let two = Lane4::splat_f32(2.0);
        let three = Lane4::splat_f32(3.0);
        d.0[q] = t.mul(t).mul(three.sub(two.mul(t)));
    });
}

/// `smoothstep` over `count` lanes; `flags` bit 3 marks `e1` as a precomputed `1 / den`.
#[inline(never)]
pub(super) fn smoothstep_lanes(
    regs: &mut [Lane16],
    dst: u16,
    x: u16,
    e0: u16,
    e1: u16,
    count: u8,
    flags: u8,
) {
    if try_smoothstep(regs, dst, x, e0, e1, count, flags).is_none() {
        smoothstep_lanes_checked(regs, dst, x, e0, e1, count, flags);
    }
}

#[inline(always)]
fn try_smoothstep(
    regs: &mut [Lane16],
    dst: u16,
    x: u16,
    e0: u16,
    e1: u16,
    count: u8,
    flags: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let fixed_x = flags & 0b100 != 0;
    let fixed_e0 = flags & 0b1 != 0;
    let fixed_e1 = flags & 0b10 != 0;
    let precomputed = flags & 0b1000 != 0;
    let x_len = if fixed_x { 1 } else { count_i };
    let e0_len = if fixed_e0 { 1 } else { count_i };
    let e1_len = if fixed_e1 { 1 } else { count_i };
    let x_slice = split.pick(usize::from(x), x_len)?;
    let e0_slice = split.pick(usize::from(e0), e0_len)?;
    let e1_slice = split.pick(usize::from(e1), e1_len)?;
    let x_iter = if fixed_x {
        LaneSrcIter::Fixed(core::iter::repeat_n(x_slice.first()?, count_i))
    } else {
        LaneSrcIter::Seq(x_slice.iter())
    };
    let e0_iter = if fixed_e0 {
        LaneSrcIter::Fixed(core::iter::repeat_n(e0_slice.first()?, count_i))
    } else {
        LaneSrcIter::Seq(e0_slice.iter())
    };
    let e1_iter = if fixed_e1 {
        LaneSrcIter::Fixed(core::iter::repeat_n(e1_slice.first()?, count_i))
    } else {
        LaneSrcIter::Seq(e1_slice.iter())
    };
    let dst_win = split.dst;
    for (((xr, e0r), e1r), d) in x_iter.zip(e0_iter).zip(e1_iter).zip(dst_win.iter_mut()) {
        smoothstep_one(d, xr, e0r, e1r, precomputed);
    }
    Some(())
}

/// One register of the checked smoothstep loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn smoothstep_step(regs: &mut [Lane16], dst: u16, x: u16, e0: u16, e1: u16, k: u16, flags: u8) {
    let precomputed = flags & 0b1000 != 0;
    let xv = rd(
        regs,
        if flags & 0b100 != 0 {
            x
        } else {
            x.wrapping_add(k)
        },
    );
    let e0v = rd(
        regs,
        if flags & 0b1 != 0 {
            e0
        } else {
            e0.wrapping_add(k)
        },
    );
    let e1v = rd(
        regs,
        if flags & 0b10 != 0 {
            e1
        } else {
            e1.wrapping_add(k)
        },
    );
    let num = xv.sub(e0v);
    let raw = if precomputed {
        num.mul(e1v)
    } else {
        num.div(e1v.sub(e0v))
    };
    let t = raw.max(Lane16::splat_f32(0.0)).min(Lane16::splat_f32(1.0));
    let two = Lane16::splat_f32(2.0);
    let three = Lane16::splat_f32(3.0);
    wr(
        regs,
        dst.wrapping_add(k),
        t.mul(t).mul(three.sub(two.mul(t))),
    );
}

#[cold]
#[inline(never)]
fn smoothstep_lanes_checked(
    regs: &mut [Lane16],
    dst: u16,
    x: u16,
    e0: u16,
    e1: u16,
    count: u8,
    flags: u8,
) {
    for k in 0..u16::from(count) {
        smoothstep_step(regs, dst, x, e0, e1, k, flags);
    }
}

#[cold]
#[inline(never)]
pub(super) fn exec_discard(
    mask_stack: &mut [Lane16; MASK_STACK_DEPTH],
    sp: usize,
    retired: Lane16,
    discarded: Lane16,
    active: Lane16,
) -> (LaneUpdate, bool) {
    let retired = retired.or(active);
    let discarded = discarded.or(active);
    let top = st(mask_stack, sp).andnot(active);
    st_set(mask_stack, sp, top);
    let active = top.andnot(retired);
    let all_active = active.mask_all();
    (
        LaneUpdate {
            retired,
            discarded,
            active,
            all_alive: false,
            all_active,
        },
        retired.mask_all(),
    )
}

/// Writes a partially active `return vec4` and retires the lanes that returned.
/// Cold: the all-lanes-active fragment return, and the vertex return, run inline in
/// `run_impl` because they end every batch of a uniform shader.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_divergent_return(
    regs: &[Lane16],
    mask_stack: &[Lane16; MASK_STACK_DEPTH],
    sp: usize,
    outs: &mut Outs<'_>,
    src: u16,
    retired: Lane16,
    discarded: Lane16,
    active: Lane16,
    all_alive: bool,
    all_active: bool,
) -> (LaneUpdate, bool) {
    if !active.mask_any() {
        return (
            LaneUpdate {
                retired,
                discarded,
                active,
                all_alive,
                all_active,
            },
            false,
        );
    }
    if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
        for (c, slot) in out.iter_mut().enumerate() {
            let v = rd(regs, src.wrapping_add(c as u16));
            *slot = Lane16::select(active, v, *slot);
        }
    }
    let retired = retired.or(active);
    let active = st(mask_stack, sp).andnot(retired);
    let all_active = active.mask_all();
    (
        LaneUpdate {
            retired,
            discarded,
            active,
            all_alive: false,
            all_active,
        },
        retired.mask_all(),
    )
}

/// Merges a `ReturnVec4`'s four color registers into the primary output for the active lanes,
/// keeping an inactive lane's earlier value. Cold: one call ends a batch.
#[cold]
#[inline(never)]
pub(super) fn merge_frag_return(outs: &mut Outs<'_>, regs: &[Lane16], src: u16, active: &Lane16) {
    if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
        for (c, slot) in out.iter_mut().enumerate() {
            *slot = Lane16::select(*active, rd(regs, src.wrapping_add(c as u16)), *slot);
        }
    }
}

/// Lane state an exit hands back to the wide interpreter; the new masks are written in place.
pub(super) struct ExitState {
    pub(super) all_alive: bool,
    pub(super) all_active: bool,
    pub(super) stop: bool,
}

/// Slow-path `discard`: updates the live masks in place so the wide interpreter keeps no
/// address-taken `Lane16` locals.
#[cold]
#[inline(never)]
pub(super) fn discard_slow(masks: &mut LaneMasks, sp: usize) -> ExitState {
    let active = masks.active;
    let retired = masks.retired.or(active);
    let discarded = masks.discarded.or(active);
    let top = st(&masks.stack, sp).andnot(active);
    st_set(&mut masks.stack, sp, top);
    let active = top.andnot(retired);
    masks.retired = retired;
    masks.discarded = discarded;
    masks.active = active;
    ExitState {
        all_alive: false,
        all_active: active.mask_all(),
        stop: retired.mask_all(),
    }
}

/// Slow-path `return vec4`: uniform fragment returns, the masked fragment exit, and the vertex
/// output copy, all with the lane masks updated in place.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_return_slow(
    regs: &mut [Lane16],
    masks: &mut LaneMasks,
    outs: &mut Outs<'_>,
    src: u16,
    sp: usize,
    fragment: bool,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if fragment && all_active {
        if let Some(row) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
            row[0] = rd(regs, src);
            row[1] = rd(regs, src.wrapping_add(1));
            row[2] = rd(regs, src.wrapping_add(2));
            row[3] = rd(regs, src.wrapping_add(3));
        }
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    // At mask depth 0 the active mask is the still-live mask, so every remaining lane returns
    // together; the packed interpreter merges that case the same way.
    if fragment && sp == 0 && masks.retired.or(masks.active).mask_all() {
        merge_frag_return(outs, regs, src, &masks.active);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    if fragment {
        let active = masks.active;
        if !active.mask_any() {
            return ExitState {
                all_alive,
                all_active,
                stop: false,
            };
        }
        if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
            for (c, slot) in out.iter_mut().enumerate() {
                let v = rd(regs, src.wrapping_add(c as u16));
                *slot = Lane16::select(active, v, *slot);
            }
        }
        let retired = masks.retired.or(active);
        let active = st(&masks.stack, sp).andnot(retired);
        let all_active = active.mask_all();
        masks.retired = retired;
        masks.active = active;
        return ExitState {
            all_alive: false,
            all_active,
            stop: retired.mask_all(),
        };
    }
    if let Some(v_out) = outs.vert.as_mut() {
        for (c, slot) in v_out.iter_mut().take(4).enumerate() {
            *slot = rd(regs, src.wrapping_add(c as u16));
        }
    }
    ExitState {
        all_alive,
        all_active,
        stop: true,
    }
}

/// Scalar ALU and comparison ops of the wide interpreter, outlined so `run_slow` keeps no lane
/// values in its frame.
#[inline(never)]
pub(super) fn exec_alu_slow(regs: &mut [Lane16], op: &Op, const_pool: &[u32]) {
    match *op {
        Op::Mov { dst, src } => {
            let v = rd(regs, src);
            wr(regs, dst, v);
        }
        Op::LoadConst { dst, idx } => {
            let bits = const_pool.get(idx as usize).copied().unwrap_or(0);
            wr(regs, dst, Lane16::splat_f32(f32::from_bits(bits)));
        }
        Op::Add { dst, a, b } => {
            let v = rd(regs, a).add(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Sub { dst, a, b } => {
            let v = rd(regs, a).sub(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Mul { dst, a, b } => {
            let v = rd(regs, a).mul(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::MulAdd { dst, a, b, c } => {
            let v = rd(regs, a).mul_add(rd(regs, b), rd(regs, c));
            wr(regs, dst, v);
        }
        Op::Div { dst, a, b } => {
            let v = rd(regs, a).div(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Neg { dst, src } => {
            let v = rd(regs, src).neg();
            wr(regs, dst, v);
        }
        Op::Lt { dst, a, b } => {
            let v = rd(regs, a).lt(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Le { dst, a, b } => {
            let v = rd(regs, a).le(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Gt { dst, a, b } => {
            let v = rd(regs, a).gt(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Ge { dst, a, b } => {
            let v = rd(regs, a).ge(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Step { dst, edge, x } => {
            let v = rd(regs, x).ge(rd(regs, edge)).and(Lane16::splat_f32(1.0));
            wr(regs, dst, v);
        }
        Op::Eq { dst, a, b } => {
            let v = rd(regs, a).eq(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Ne { dst, a, b } => {
            let v = rd(regs, a).ne(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::And { dst, a, b } => {
            let v = rd(regs, a).and(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Or { dst, a, b } => {
            let v = rd(regs, a).or(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Not { dst, src } => {
            let v = rd(regs, src).eq(Lane16::zero());
            wr(regs, dst, v);
        }
        Op::Select { dst, cond, t, f } => {
            let v = Lane16::select(mask_from_nonzero(rd(regs, cond)), rd(regs, t), rd(regs, f));
            wr(regs, dst, v);
        }
        Op::Sqrt { dst, src } => {
            let v = rd(regs, src).sqrt();
            wr(regs, dst, v);
        }
        Op::Rsqrt { dst, src } => {
            let v = rd(regs, src).rsqrt();
            wr(regs, dst, v);
        }
        Op::Abs { dst, src } => {
            let v = rd(regs, src).abs();
            wr(regs, dst, v);
        }
        Op::Floor { dst, src } => {
            let v = rd(regs, src).floor();
            wr(regs, dst, v);
        }
        Op::Fract { dst, src } => {
            let v = rd(regs, src).fract();
            wr(regs, dst, v);
        }
        Op::Min { dst, a, b } => {
            let v = rd(regs, a).min(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Max { dst, a, b } => {
            let v = rd(regs, a).max(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Clamp { dst, x, lo, hi } => {
            let v = rd(regs, x).max(rd(regs, lo)).min(rd(regs, hi));
            wr(regs, dst, v);
        }
        _ => {}
    }
}

/// `dot3` and `normalize(vec3)` of the wide interpreter, one `Lane4` per quad so the wide
/// live sets stay within the XMM registers.
#[inline(never)]
pub(super) fn dot3_slow(regs: &mut [Lane16], dst: u16, a: u16, b: u16) {
    for_quads!(q, {
        let q = q as u8;
        let (a0, a1, a2) = (
            get_q4(regs, a, q),
            get_q4(regs, a + 1, q),
            get_q4(regs, a + 2, q),
        );
        let (b0, b1, b2) = (
            get_q4(regs, b, q),
            get_q4(regs, b + 1, q),
            get_q4(regs, b + 2, q),
        );
        let v = a0.mul(b0).add(a1.mul(b1)).add(a2.mul(b2));
        set_q4(regs, dst, q, v);
    });
}

#[inline(never)]
pub(super) fn norm3_slow(regs: &mut [Lane16], dst: u16, src: u16) {
    for_quads!(q, {
        let q = q as u8;
        let (x, y, z) = (
            get_q4(regs, src, q),
            get_q4(regs, src + 1, q),
            get_q4(regs, src + 2, q),
        );
        let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
        let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
        set_q4(regs, dst, q, x.mul(inv));
        set_q4(regs, dst + 1, q, y.mul(inv));
        set_q4(regs, dst + 2, q, z.mul(inv));
    });
}
