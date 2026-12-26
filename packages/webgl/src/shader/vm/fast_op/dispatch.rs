// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    activate, exec_discard, exec_divergent_return, exec_texel_fetch_fast, mask_from_nonzero,
    merge_frag_return, push_depth, st, st_set, Ctx, FastRegs, LaneMasks, Outs, RegFile,
    FAST_REG_CAP,
};
use super::chains::{
    exec_abs_fast, exec_deriv_fast, exec_dot3_max, exec_fract_fast, exec_masked_fast,
    exec_mul_chain3, exec_mul_mul_add_exit_vec_bin2, exec_norm3_fast, exec_rare_arm,
    exec_sample_2d_shadow_dispatch, exec_sub_mul_add_chain, exec_sub_mul_masked_add_chain,
    exec_vec3_fast, exec_vec3_sub_norm3, exec_vec_bin_norm3, exec_vec_bin_smooth_u_chain,
};
use super::cold_ops::{exec_cold_fast, exec_rare_fast};
use super::math_ops::{
    cmp_mask_byte, exec_arg_dot3_fast, exec_arg_dot3_vec_fmsub2_fast, exec_mul_fract_fast,
    exec_reduce_dot3_fast, exec_scalar_sin_chain_fast, exec_scalar_sin_chain_masked,
    exec_sin_mul_fract_active,
};
use super::sample_ops::{
    exec_load_input_store_fast, exec_load_reg_indexed, exec_load_uniform_indexed,
    exec_sample_2d_fast, exec_sample_escape_fast, exec_sampler_other_fast, exec_vec_load,
    exec_vec_load_return_fast, exec_vec_store,
};
use super::span_ops::exec_uniform_span;
use super::vec_ops::{
    exec_bitwise_fast, exec_cold_math_pair, exec_dot3_fast, exec_int_fast, exec_math_fast,
    exec_mul_add_mul_add_fast, exec_sqrt_mul_mul_add_fast, exec_sub_mul_add_cold,
    exec_transcendental_fast, exec_vec_bin_fast, exec_vec_bin_s_fast, exec_vec_bin_s_mul_add_fast,
    exec_vec_bin_s_mul_mul_fast, exec_vec_bin_s_mul_sub_fast, exec_vec_clamp_s_cold,
    exec_vec_fmadd_fast, exec_vec_fmadd_floor_fract_interleaved, exec_vec_fmadd_s_fast,
    exec_vec_fmsub_s_cold, exec_vec_masked_fmadd_s_fast, exec_vec_op_fast, exec_vec_select_cold,
    exec_vec_un_fast,
};
use super::super::util::{cmp_mask4_code, loop_cond_mask};
use super::{FastOp, Tag};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{CmpOp, Op};

/// Lane state an exit hands back to the hot loop; the new active mask is written in place.
pub(super) struct ExitState {
    pub(super) all_alive: bool,
    pub(super) all_active: bool,
    pub(super) stop: bool,
}

/// `discard` and the divergent `return vec4`. The first exit of a run is also where
/// `retired`/`discarded` are initialized, so the hot loop's prologue stores neither.
#[inline(never)]
fn exec_exit_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if all_alive {
        masks.retired = Lane16::zero();
        masks.discarded = Lane16::zero();
    }
    let (state, stop) = if op.tag() == Tag::Discard {
        exec_discard(
            &mut masks.stack,
            sp,
            masks.retired,
            masks.discarded,
            masks.active,
        )
    } else {
        exec_divergent_return(
            &regs[..],
            &masks.stack,
            sp,
            outs,
            op.ra(),
            masks.retired,
            masks.discarded,
            masks.active,
            all_alive,
            all_active,
        )
    };
    masks.retired = state.retired;
    masks.discarded = state.discarded;
    masks.active = state.active;
    ExitState {
        all_alive: state.all_alive,
        all_active: state.all_active,
        stop,
    }
}

/// `return vec4` slow path: masked fragment merge/exit and the vertex output copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_return_vec4_slow(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if op.tag() == Tag::VecLoadInputReturnVec4 {
        return exec_vec_load_return_fast(regs, ctx, outs, masks, op, sp, all_alive, all_active);
    }
    // Defensive second call site keeps `exec_rare_arm` outlined under `wasm-opt -O3`.
    if op.tag() == 0xFF {
        let _ = exec_rare_arm(regs, masks, ctx, outs, op, sp, all_alive, all_active);
        let mut last_shadow = None;
        exec_sample_2d_shadow_dispatch(regs, ctx, &masks.active, all_active, op, &mut last_shadow);
    }
    let fragment = ctx.fragment;
    let src = op.ra();
    let still_live = if all_alive {
        masks.active
    } else {
        masks.retired.or(masks.active)
    };
    if fragment && sp == 0 && still_live.mask_all() {
        merge_frag_return(outs, &regs[..], src, &masks.active);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    if fragment {
        return exec_exit_fast(regs, outs, masks, op, sp, all_alive, all_active);
    }
    if let Some(v_out) = outs.vert.as_mut() {
        for (c, slot) in v_out.iter_mut().take(4).enumerate() {
            *slot = regs[usize::from((src + c as u16) as u8)];
        }
    }
    ExitState {
        all_alive,
        all_active,
        stop: true,
    }
}

/// `MaskElse` and `ExitIf`: the rare else/exit ops, which share the wide interpreter's
/// `exec_loop_ctl`. Returns target, sp and all_active packed in one `u64` so `run` needs no
/// address-taken flow locals; `u32::MAX` means the block did not branch.
#[inline(never)]
fn exec_loop_ctl_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    // Defensive second call site keeps `exec_loop_escape_chain` outlined under `wasm-opt -O3`;
    // tag 0xff is never emitted and remaining 0 makes the helper a no-op.
    if op.tag() == 0xFF {
        let tail = [op; 10];
        let _ = exec_loop_escape_chain::<false>(regs, masks, op, &tail[..5], sp, all_alive, 0);
        let _ = exec_loop_escape_chain::<true>(regs, masks, op, &tail, sp, all_alive, 0);
        let _ = exec_loop_escape_quads_cold::<false>(regs, masks, op, &tail[..5], sp, all_alive, 0);
        let _ = exec_loop_escape_quads_cold::<true>(regs, masks, op, &tail, sp, all_alive, 0);
        exec_vec_fmadd_floor_fract_interleaved(regs, op);
        exec_vec_fmadd_s_fast(regs, &masks.active, op, all_active);
    }
    let mut regs = FastRegs(regs);
    let mut sp = sp;
    let mut all_active = all_active;
    // Inlined `MaskElse`/`ExitIf` bodies: constructing an `Op` for the shared `exec_loop_ctl`
    // would need a 48-byte shadow frame.
    let target = match op.tag() {
        Tag::MaskElseAdd => {
            let target = if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(u32::from(op.imm()))
                }
            } else {
                None
            };
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.ra()))
                };
                regs.wr(op.ra(), out);
            }
            target
        }
        Tag::MaskElse => {
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(u32::from(op.imm()))
                }
            } else {
                None
            }
        }
        Tag::ExitIf => {
            let leaving = masks.active.and(mask_from_nonzero(regs.rd(op.ra())));
            let still = regs.rd(op.rb()).andnot(leaving);
            regs.wr(op.rb(), still);
            let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(u32::from(op.imm()))
            }
        }
        Tag::MaskPopMaskedAddLoopEnd => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            }
            let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
            let out = if all_active {
                v
            } else {
                Lane16::select(masks.active, v, regs.rd(op.ra()))
            };
            regs.wr(op.ra(), out);
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            }
            Some(u32::from(op.imm()))
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

#[derive(Clone, Copy)]
struct LoopQuadResult {
    used: u32,
    last_cont_any: bool,
    last_v8: Lane4,
    last_ds2: Lane4,
    last_t8: Lane4,
    prev_t8: Lane4,
    prev_i: Lane4,
    prev_flag: Lane4,
}

#[inline(always)]
fn loop_counter_lt<const INT_COUNTER: bool>(i_val: Lane4, limit: Lane4) -> Lane4 {
    if INT_COUNTER {
        i_val.i32_lt(limit)
    } else {
        i_val.lt(limit)
    }
}

#[inline(always)]
fn loop_counter_add<const INT_COUNTER: bool>(i_val: Lane4, step: Lane4) -> Lane4 {
    if INT_COUNTER {
        i_val.i32_add(step)
    } else {
        i_val.add(step)
    }
}

/// Iterations that run with every lane active because the loop header's uniform condition
/// admits inactive quad lanes at the coverage root (`loop_cond_mask`). Returns the length of
/// that prefix, bounded by `remaining`, from the current register state.
#[inline(never)]
fn loop_widen_prefix<const INT_COUNTER: bool>(
    regs: &[Lane16; FAST_REG_CAP],
    masks: &LaneMasks,
    head: FastOp,
    tail: &[FastOp],
    all_alive: bool,
    remaining: u32,
) -> u32 {
    let (chain, sub_mul, masked_add_chain, _iter_add, i_step) =
        loop_escape_ops::<INT_COUNTER>(head, tail);
    let (rb7, rc7, cmp_code) = (chain.b(), chain.c(), chain.e());
    let zy_reg = rb7.wrapping_add(1);
    let re8 = sub_mul.e();
    let op3_c = masked_add_chain.c();
    let hi = (masked_add_chain.imm() >> 8) as u8;
    let (i_reg, limit_reg, flag_reg) = (head.a(), head.b(), head.c());
    let mut prefix = remaining;
    for q in 0..4usize {
        let q = q & 3;
        let active = if all_alive {
            Lane4::all_ones()
        } else {
            Lane4::all_ones().andnot(masks.retired.0[q])
        };
        let mut flag_nz = regs[usize::from(flag_reg)].0[q].ne(Lane4::zero());
        let mut zx = regs[usize::from(rb7)].0[q];
        let mut zy = regs[usize::from(zy_reg)].0[q];
        let mut i_val = regs[usize::from(i_reg)].0[q];
        let limit = regs[usize::from(limit_reg)].0[q];
        let threshold = regs[usize::from(rc7)].0[q];
        let scale = regs[usize::from(re8)].0[q];
        let cx = regs[usize::from(op3_c)].0[q];
        let cy = regs[usize::from(hi)].0[q];
        let i_step_val = regs[usize::from(i_step)].0[q];
        let mut used = 0u32;
        while used < remaining {
            let cond = loop_counter_lt::<INT_COUNTER>(i_val, limit).and(flag_nz);
            if !cond.mask_all() {
                break;
            }
            let t = zx.mul(zx);
            let (dot, ds2) = dot_ds2(zy, t);
            let leaving = active.and(cmp_mask4_code(cmp_code, dot, threshold));
            flag_nz = flag_nz.andnot(leaving);
            let cont = active.and(flag_nz);
            let new_i = Lane4::select(
                active,
                loop_counter_add::<INT_COUNTER>(i_val, i_step_val),
                i_val,
            );
            let t8 = t.sub(ds2);
            let v8 = scale.mul(zx);
            let v = t8.add(cx);
            let v2 = v8.mul_add(zy, cy);
            zx = Lane4::select(cont, v, zx);
            zy = Lane4::select(cont, v2, zy);
            i_val = new_i;
            used += 1;
        }
        if used < prefix {
            prefix = used;
        }
    }
    prefix
}

/// Decodes the body ops and step register for either the 5-op float tail (`INT_COUNTER = false`)
/// or the 10-op integer tail (`INT_COUNTER = true`).
#[inline(always)]
fn loop_escape_ops<const INT_COUNTER: bool>(
    head: FastOp,
    tail: &[FastOp],
) -> (FastOp, FastOp, FastOp, FastOp, u8) {
    if INT_COUNTER {
        let step_add = tail[7];
        let i_step = if step_add.b() == head.a() {
            step_add.c()
        } else {
            step_add.b()
        };
        (tail[2], tail[3], tail[4], tail[5], i_step)
    } else {
        (tail[0], tail[1], tail[2], tail[3], tail[4].c())
    }
}

/// Non-`Gt` escape loops keep the generic comparison switch out of the hot function; the four
/// quads share one runtime loop so the cold code stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_loop_escape_quads_cold<const INT_COUNTER: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &LaneMasks,
    head: FastOp,
    tail: &[FastOp],
    sp: usize,
    all_alive: bool,
    remaining: u32,
) -> [LoopQuadResult; 4] {
    let (chain, sub_mul, masked_add_chain, iter_add, i_step) =
        loop_escape_ops::<INT_COUNTER>(head, tail);
    let (ra7, rb7, rc7, rd7, cmp_code) = (chain.a(), chain.b(), chain.c(), chain.d(), chain.e());
    let zy_reg = rb7.wrapping_add(1);
    let ra7n = ra7.wrapping_add(1);
    let ra8 = sub_mul.a();
    let re8 = sub_mul.e();
    let op3_c = masked_add_chain.c();
    let hi = (masked_add_chain.imm() >> 8) as u8;
    let iter_dst = iter_add.a();
    let iter_step = iter_add.c();
    let i_reg = head.a();
    let limit_reg = head.b();
    let flag_reg = head.c();
    let mut results = [LoopQuadResult {
        used: 0,
        last_cont_any: false,
        last_v8: Lane4::zero(),
        last_ds2: Lane4::zero(),
        last_t8: Lane4::zero(),
        prev_t8: Lane4::zero(),
        prev_i: Lane4::zero(),
        prev_flag: Lane4::zero(),
    }; 4];
    let parent_raw = st(&masks.stack, sp);
    let root_raw = st(&masks.stack, 0);
    let i_lane = regs[usize::from(i_reg)];
    let limit_lane = regs[usize::from(limit_reg)];
    let initial_cond = Lane16(core::array::from_fn(|q| {
        loop_counter_lt::<INT_COUNTER>(i_lane.0[q], limit_lane.0[q])
    }))
    .and(regs[usize::from(flag_reg)].ne(Lane16::zero()));
    let widen_prefix = if parent_raw.mask_all() {
        remaining
    } else if remaining > 0
        && parent_raw.0.map(|q| q.to_bits()) == root_raw.0.map(|q| q.to_bits())
        && initial_cond.mask_all()
    {
        loop_widen_prefix::<INT_COUNTER>(regs, masks, head, tail, all_alive, remaining)
    } else {
        0
    };
    for q in 0..4usize {
        let q = q & 3;
        let outer = st(&masks.stack, sp).0[q];
        let retired_q = if all_alive {
            Lane4::zero()
        } else {
            masks.retired.0[q]
        };
        let base_wide = Lane4::all_ones().andnot(retired_q);
        let base_narrow = outer.andnot(retired_q);
        let base_at = |k: u32| {
            if k < widen_prefix {
                base_wide
            } else {
                base_narrow
            }
        };
        let initial_flag = regs[usize::from(flag_reg)].0[q];
        let mut flag_nz = initial_flag.ne(Lane4::zero());
        let mut prev_flag_nz = flag_nz;
        let mut zx = regs[usize::from(rb7)].0[q];
        let mut zy = regs[usize::from(zy_reg)].0[q];
        let mut iter = regs[usize::from(iter_dst)].0[q];
        let mut i_val = regs[usize::from(i_reg)].0[q];
        let mut prev_i = i_val;
        let init_t8 = regs[usize::from(ra8)].0[q];
        let mut last_t8_carried = init_t8;
        let mut last_t8 = init_t8;
        let mut prev_t8 = init_t8;
        let mut last_v8 = regs[usize::from(ra7)].0[q];
        let mut last_ds2 = regs[usize::from(ra7n)].0[q];
        let limit = regs[usize::from(limit_reg)].0[q];
        let threshold = regs[usize::from(rc7)].0[q];
        let scale = regs[usize::from(re8)].0[q];
        let cx = regs[usize::from(op3_c)].0[q];
        let cy = regs[usize::from(hi)].0[q];
        let iter_step_val = regs[usize::from(iter_step)].0[q];
        let i_step_val = regs[usize::from(i_step)].0[q];
        let mut used = 0u32;
        let mut last_cont_any = false;
        let mut active = base_at(0)
            .and(loop_counter_lt::<INT_COUNTER>(i_val, limit))
            .and(flag_nz);
        if remaining > 0 && active.mask_any() {
            loop {
                let iter_flag_nz = flag_nz;
                let iter_i = i_val;
                let t = zx.mul(zx);
                let dot = zy.mul_add(zy, t);
                let cmp = cmp_mask4_code(cmp_code, dot, threshold);
                let leaving = active.and(cmp);
                flag_nz = flag_nz.andnot(leaving);
                let cont = active.and(flag_nz);
                let new_i = Lane4::select(
                    active,
                    loop_counter_add::<INT_COUNTER>(i_val, i_step_val),
                    i_val,
                );
                let active_next = base_at(used + 1)
                    .and(loop_counter_lt::<INT_COUNTER>(new_i, limit))
                    .and(flag_nz);
                let next_any = active_next.mask_any();
                let ds2 = zy.mul(zy);
                let t8 = t.sub(ds2);
                let v8 = scale.mul(zx);
                let v = t8.add(cx);
                let v2 = v8.mul_add(zy, cy);
                let new_zx = Lane4::select(cont, v, zx);
                let new_zy = Lane4::select(cont, v2, zy);
                let new_iter = Lane4::select(cont, iter.add(iter_step_val), iter);
                used += 1;
                zx = new_zx;
                zy = new_zy;
                iter = new_iter;
                i_val = new_i;
                if !next_any | (used >= remaining) {
                    last_v8 = v8;
                    last_ds2 = ds2;
                    last_t8 = t8;
                    prev_t8 = last_t8_carried;
                    prev_i = iter_i;
                    prev_flag_nz = iter_flag_nz;
                    last_cont_any = cont.mask_any();
                    break;
                }
                last_t8_carried = t8;
                active = active_next;
            }
        }
        let initial_flag_end = regs[usize::from(flag_reg)].0[q];
        let initial_nz = initial_flag_end.ne(Lane4::zero());
        regs[usize::from(rb7)].0[q] = zx;
        regs[usize::from(zy_reg)].0[q] = zy;
        regs[usize::from(iter_dst)].0[q] = iter;
        regs[usize::from(i_reg)].0[q] = i_val;
        regs[usize::from(rd7)].0[q] =
            Lane4::select(initial_nz, initial_flag_end.and(flag_nz), initial_flag_end);
        results[q] = LoopQuadResult {
            used,
            last_cont_any,
            last_v8,
            last_ds2,
            last_t8,
            prev_t8,
            prev_i,
            prev_flag: Lane4::select(
                initial_nz,
                initial_flag_end.and(prev_flag_nz),
                initial_flag_end,
            ),
        };
    }
    results
}

/// `dot = zy * zy + t` and `ds2 = zy * zy`, sharing the one multiply where `mul_add` is a
/// separate multiply and add (wasm32 without `+relaxed-simd`). Native and `+relaxed-simd` keep
/// the fused `mul_add`, which the wide VM also uses, so parity stays bit-identical.
#[inline(always)]
fn dot_ds2(zy: Lane4, t: Lane4) -> (Lane4, Lane4) {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "relaxed-simd")))]
    {
        let ds2 = zy.mul(zy);
        (ds2.add(t), ds2)
    }
    #[cfg(not(all(target_arch = "wasm32", not(target_feature = "relaxed-simd"))))]
    {
        (zy.mul_add(zy, t), zy.mul(zy))
    }
}

/// Bit pattern shared by all four lanes of `v`, or `None` when the lanes differ.
#[inline(always)]
fn uniform_bits(v: Lane4) -> Option<u32> {
    let b = v.to_bits();
    if b[0] == b[1] && b[0] == b[2] && b[0] == b[3] {
        Some(b[0])
    } else {
        None
    }
}

/// Uniform scalar counter for the all-4-active Phase 1 loop and the iteration cap that leaves
/// at least one iteration for the masked loop.
struct Phase1Counter {
    cap: u32,
    i_bits: u32,
    step_bits: u32,
    limit_bits: u32,
}

/// Phase 1 eligibility: all four lanes active, a spare iteration for Phase 2, and a uniform
/// counter, limit and strictly positive step that makes progress.
#[inline(always)]
fn phase1_eligible<const INT_COUNTER: bool>(
    active: Lane4,
    i_val: Lane4,
    limit: Lane4,
    step: Lane4,
    remaining: u32,
) -> Option<Phase1Counter> {
    if remaining < 2 || !active.mask_all() {
        return None;
    }
    let (i_bits, step_bits, limit_bits) = (
        uniform_bits(i_val)?,
        uniform_bits(step)?,
        uniform_bits(limit)?,
    );
    let cap = if INT_COUNTER {
        let (i, l, s) = (i_bits as i32, limit_bits as i32, step_bits as i32);
        if s <= 0 || i >= l {
            return None;
        }
        let steps = (i64::from(l) - i64::from(i) + i64::from(s) - 1) / i64::from(s);
        let steps = steps.clamp(1, i64::from(u32::MAX)) as u32;
        (remaining - 1).min(steps - 1)
    } else {
        let (i, s) = (f32::from_bits(i_bits), f32::from_bits(step_bits));
        if !s.is_finite() || s <= 0.0 || i + s <= i {
            return None;
        }
        remaining - 1
    };
    Some(Phase1Counter {
        cap,
        i_bits,
        step_bits,
        limit_bits,
    })
}

/// Whole-loop Mandelbrot/iterative-escape fusion: runs every active iteration for all four quads
/// with the loop-carried registers held in SIMD locals, then reconstructs the final temp register
/// values and mask state. Returns `used | all_active << 32 | stopped << 33`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_loop_escape_chain<const INT_COUNTER: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    head: FastOp,
    tail: &[FastOp],
    sp: usize,
    all_alive: bool,
    remaining: u32,
) -> u64 {
    let (chain, sub_mul, masked_add_chain, iter_add, i_step) =
        loop_escape_ops::<INT_COUNTER>(head, tail);
    let (ra7, rb7, rc7, rd7, cmp_code) = (chain.a(), chain.b(), chain.c(), chain.d(), chain.e());
    let zy_reg = rb7.wrapping_add(1);
    let ra7n = ra7.wrapping_add(1);
    let ra8 = sub_mul.a();
    let re8 = sub_mul.e();
    let op3_c = masked_add_chain.c();
    let hi = (masked_add_chain.imm() >> 8) as u8;
    let iter_dst = iter_add.a();
    let iter_step = iter_add.c();
    let i_reg = head.a();
    let limit_reg = head.b();
    let flag_reg = head.c();
    let mut results = [LoopQuadResult {
        used: 0,
        last_cont_any: false,
        last_v8: Lane4::zero(),
        last_ds2: Lane4::zero(),
        last_t8: Lane4::zero(),
        prev_t8: Lane4::zero(),
        prev_i: Lane4::zero(),
        prev_flag: Lane4::zero(),
    }; 4];
    let parent_raw = st(&masks.stack, sp);
    let root_raw = st(&masks.stack, 0);
    let i_lane = regs[usize::from(i_reg)];
    let limit_lane = regs[usize::from(limit_reg)];
    let initial_cond = Lane16(core::array::from_fn(|q| {
        loop_counter_lt::<INT_COUNTER>(i_lane.0[q], limit_lane.0[q])
    }))
    .and(regs[usize::from(flag_reg)].ne(Lane16::zero()));
    let widen_prefix = if parent_raw.mask_all() {
        remaining
    } else if remaining > 0
        && parent_raw.0.map(|q| q.to_bits()) == root_raw.0.map(|q| q.to_bits())
        && initial_cond.mask_all()
    {
        loop_widen_prefix::<INT_COUNTER>(regs, masks, head, tail, all_alive, remaining)
    } else {
        0
    };
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let outer = st(&masks.stack, sp).0[q];
            let retired_q = if all_alive {
                Lane4::zero()
            } else {
                masks.retired.0[q]
            };
            let base_wide = Lane4::all_ones().andnot(retired_q);
            let base_narrow = outer.andnot(retired_q);
            let base_at = |k: u32| {
                if k < widen_prefix {
                    base_wide
                } else {
                    base_narrow
                }
            };
            let initial_flag = regs[usize::from(flag_reg)].0[q];
            let mut flag_nz = initial_flag.ne(Lane4::zero());
            let mut prev_flag_nz = flag_nz;
            let mut zx = regs[usize::from(rb7)].0[q];
            let mut zy = regs[usize::from(zy_reg)].0[q];
            let mut iter = regs[usize::from(iter_dst)].0[q];
            let mut i_val = regs[usize::from(i_reg)].0[q];
            let mut prev_i = i_val;
            let init_t8 = regs[usize::from(ra8)].0[q];
            let mut last_t8_carried = init_t8;
            let mut last_t8 = init_t8;
            let mut prev_t8 = init_t8;
            let mut last_v8 = regs[usize::from(ra7)].0[q];
            let mut last_ds2 = regs[usize::from(ra7n)].0[q];
            let limit = regs[usize::from(limit_reg)].0[q];
            let threshold = regs[usize::from(rc7)].0[q];
            let scale = regs[usize::from(re8)].0[q];
            let cx = regs[usize::from(op3_c)].0[q];
            let cy = regs[usize::from(hi)].0[q];
            let iter_step_val = regs[usize::from(iter_step)].0[q];
            let i_step_val = regs[usize::from(i_step)].0[q];
            let mut used = 0u32;
            let mut last_cont_any = false;
            // Two iterations per loop pass halve the stack and remaining-budget checks; the
            // last-iteration temp values are saved only on the exit path so they stay out of the
            // loop-carried vector set.
            let mut active = base_at(0)
                .and(loop_counter_lt::<INT_COUNTER>(i_val, limit))
                .and(flag_nz);
            if remaining > 0 && active.mask_any() {
                // Phase 1: while all four lanes are active and the counter has iterations left,
                // every lane continues, so no select, flag masking or vector counter update is
                // needed. It stops one iteration short so the masked loop handles the final
                // counter step and any escaping iteration.
                if let Some(mut p1) =
                    phase1_eligible::<INT_COUNTER>(active, i_val, limit, i_step_val, remaining)
                {
                    let cap = p1.cap.min(widen_prefix.saturating_sub(1));
                    while used < cap {
                        let t = zx.mul(zx);
                        let (dot, ds2) = dot_ds2(zy, t);
                        if dot.gt(threshold).mask_any() {
                            break;
                        }
                        if !INT_COUNTER {
                            let next = f32::from_bits(p1.i_bits) + f32::from_bits(p1.step_bits);
                            let continues = next < f32::from_bits(p1.limit_bits);
                            if !continues {
                                break;
                            }
                            p1.i_bits = next.to_bits();
                        }
                        let t8 = t.sub(ds2);
                        let v8 = scale.mul(zx);
                        zx = t8.add(cx);
                        zy = v8.mul_add(zy, cy);
                        iter = iter.add(iter_step_val);
                        last_t8_carried = t8;
                        used += 1;
                    }
                    if used > 0 {
                        i_val = if INT_COUNTER {
                            let delta = (used as i32).wrapping_mul(p1.step_bits as i32);
                            Lane4::splat_i32((p1.i_bits as i32).wrapping_add(delta))
                        } else {
                            Lane4::splat_bits(p1.i_bits)
                        };
                    }
                }
                active = base_at(used)
                    .and(loop_counter_lt::<INT_COUNTER>(i_val, limit))
                    .and(flag_nz);
                loop {
                    let iter_flag_nz = flag_nz;
                    let iter_i = i_val;
                    let t = zx.mul(zx);
                    let (dot, ds2) = dot_ds2(zy, t);
                    let cmp = dot.gt(threshold);
                    let leaving = active.and(cmp);
                    flag_nz = flag_nz.andnot(leaving);
                    let cont = active.and(flag_nz);
                    let new_i = Lane4::select(
                        active,
                        loop_counter_add::<INT_COUNTER>(i_val, i_step_val),
                        i_val,
                    );
                    let active_next = base_at(used + 1)
                        .and(loop_counter_lt::<INT_COUNTER>(new_i, limit))
                        .and(flag_nz);
                    let next_any = active_next.mask_any();
                    let t8 = t.sub(ds2);
                    let v8 = scale.mul(zx);
                    let v = t8.add(cx);
                    let v2 = v8.mul_add(zy, cy);
                    let new_zx = Lane4::select(cont, v, zx);
                    let new_zy = Lane4::select(cont, v2, zy);
                    let new_iter = Lane4::select(cont, iter.add(iter_step_val), iter);
                    used += 1;
                    zx = new_zx;
                    zy = new_zy;
                    iter = new_iter;
                    i_val = new_i;
                    if !next_any | (used >= remaining) {
                        last_v8 = v8;
                        last_ds2 = ds2;
                        last_t8 = t8;
                        prev_t8 = last_t8_carried;
                        prev_i = iter_i;
                        prev_flag_nz = iter_flag_nz;
                        last_cont_any = cont.mask_any();
                        break;
                    }
                    last_t8_carried = t8;
                    let iter_flag_nz2 = flag_nz;
                    let iter_i2 = i_val;
                    let t2 = zx.mul(zx);
                    let (dot2, ds2_2) = dot_ds2(zy, t2);
                    let cmp2 = dot2.gt(threshold);
                    let leaving2 = active_next.and(cmp2);
                    flag_nz = flag_nz.andnot(leaving2);
                    let cont2 = active_next.and(flag_nz);
                    let new_i2 = Lane4::select(
                        active_next,
                        loop_counter_add::<INT_COUNTER>(i_val, i_step_val),
                        i_val,
                    );
                    let active_next2 = base_at(used + 1)
                        .and(loop_counter_lt::<INT_COUNTER>(new_i2, limit))
                        .and(flag_nz);
                    let next_any2 = active_next2.mask_any();
                    let t8_2 = t2.sub(ds2_2);
                    let v8_2 = scale.mul(zx);
                    let v_2 = t8_2.add(cx);
                    let v2_2 = v8_2.mul_add(zy, cy);
                    let new_zx2 = Lane4::select(cont2, v_2, zx);
                    let new_zy2 = Lane4::select(cont2, v2_2, zy);
                    let new_iter2 = Lane4::select(cont2, iter.add(iter_step_val), iter);
                    used += 1;
                    zx = new_zx2;
                    zy = new_zy2;
                    iter = new_iter2;
                    i_val = new_i2;
                    if !next_any2 | (used >= remaining) {
                        last_v8 = v8_2;
                        last_ds2 = ds2_2;
                        last_t8 = t8_2;
                        prev_t8 = last_t8_carried;
                        prev_i = iter_i2;
                        prev_flag_nz = iter_flag_nz2;
                        last_cont_any = cont2.mask_any();
                        break;
                    }
                    last_t8_carried = t8_2;
                    active = active_next2;
                }
            }
            let initial_flag_end = regs[usize::from(flag_reg)].0[q];
            let initial_nz = initial_flag_end.ne(Lane4::zero());
            regs[usize::from(rb7)].0[q] = zx;
            regs[usize::from(zy_reg)].0[q] = zy;
            regs[usize::from(iter_dst)].0[q] = iter;
            regs[usize::from(i_reg)].0[q] = i_val;
            regs[usize::from(rd7)].0[q] =
                Lane4::select(initial_nz, initial_flag_end.and(flag_nz), initial_flag_end);
            results[q] = LoopQuadResult {
                used,
                last_cont_any,
                last_v8,
                last_ds2,
                last_t8,
                prev_t8,
                prev_i,
                prev_flag: Lane4::select(
                    initial_nz,
                    initial_flag_end.and(prev_flag_nz),
                    initial_flag_end,
                ),
            };
        }};
    }
    if cmp_code == CmpOp::Gt as u8 {
        quad!(0);
        quad!(1);
        quad!(2);
        quad!(3);
    } else {
        results = exec_loop_escape_quads_cold::<INT_COUNTER>(
            regs, masks, head, tail, sp, all_alive, remaining,
        );
    }
    let n_global = results.iter().map(|r| r.used).max().unwrap_or(0);
    let stopped = n_global > 0 && n_global >= remaining;
    // In the integer-counter shape, `hdr_cmp` (`t_reg`) and `hdr_and` (`u_reg`) execute before
    // the body when stopping at the back-jump cap, or after the final step when exiting normally.
    let (t_reg, u_reg, tmp_reg) = if INT_COUNTER {
        let hdr_and = tail[0];
        let t = if hdr_and.b() == flag_reg {
            hdr_and.c()
        } else {
            hdr_and.b()
        };
        (t, hdr_and.a(), tail[7].a())
    } else {
        (0, 0, 0)
    };
    if INT_COUNTER && stopped {
        for (q, result) in results.iter().enumerate() {
            let i_before = if result.used == n_global {
                result.prev_i
            } else {
                regs[usize::from(i_reg)].0[q]
            };
            let flag_before = if result.used == n_global {
                result.prev_flag
            } else {
                regs[usize::from(rd7)].0[q]
            };
            let t_val = i_before.i32_lt(regs[usize::from(limit_reg)].0[q]);
            regs[usize::from(t_reg)].0[q] = t_val;
            regs[usize::from(u_reg)].0[q] = t_val.and(flag_before);
        }
    }
    if n_global > 0 {
        let final_any = results
            .iter()
            .any(|r| r.used == n_global && r.last_cont_any);
        for (q, result) in results.iter().enumerate() {
            let zx = regs[usize::from(rb7)].0[q];
            let zy = regs[usize::from(zy_reg)].0[q];
            let r = *result;
            if final_any {
                if r.used == n_global {
                    regs[usize::from(ra7)].0[q] = r.last_v8;
                    regs[usize::from(ra7n)].0[q] = r.last_ds2;
                    regs[usize::from(ra8)].0[q] = r.last_t8;
                } else {
                    let scale = regs[usize::from(re8)].0[q];
                    let t = zx.mul(zx);
                    let ds2 = zy.mul(zy);
                    let v8 = scale.mul(zx);
                    regs[usize::from(ra7)].0[q] = v8;
                    regs[usize::from(ra7n)].0[q] = ds2;
                    regs[usize::from(ra8)].0[q] = t.sub(ds2);
                }
            } else {
                let t = zx.mul(zx);
                let dot = zy.mul_add(zy, t);
                regs[usize::from(ra7)].0[q] = t;
                regs[usize::from(ra7n)].0[q] = dot;
                let k_q = r.used;
                let r34 = if n_global == 1 || k_q == n_global {
                    r.prev_t8
                } else if k_q == n_global - 1 {
                    r.last_t8
                } else {
                    t.sub(zy.mul(zy))
                };
                regs[usize::from(ra8)].0[q] = r34;
            }
            if INT_COUNTER {
                let i_before = if r.used == n_global {
                    r.prev_i
                } else {
                    regs[usize::from(i_reg)].0[q]
                };
                regs[usize::from(tmp_reg)].0[q] = i_before.i32_add(regs[usize::from(i_step)].0[q]);
            }
        }
    }
    if INT_COUNTER && !stopped {
        for q in 0..4usize {
            let t_val = regs[usize::from(i_reg)].0[q].i32_lt(regs[usize::from(limit_reg)].0[q]);
            regs[usize::from(t_reg)].0[q] = t_val;
            regs[usize::from(u_reg)].0[q] = t_val.and(regs[usize::from(rd7)].0[q]);
        }
    }
    if n_global > 0 {
        let active = activate(st(&masks.stack, sp), masks.retired, all_alive);
        masks.active = active;
        let all_active = active.mask_all();
        u64::from(n_global) | (u64::from(all_active) << 32) | (u64::from(stopped) << 33)
    } else {
        0
    }
}

/// Executes a compiled fast program over the fixed register array.
#[inline(never)]
#[allow(clippy::too_many_lines)]
pub(in crate::shader::vm) fn run(
    fast_ops: &[FastOp],
    slow_ops: &[Op],
    mut regs: FastRegs<'_>,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active_in: Lane16,
) -> Lane16 {
    let fragment = ctx.fragment;
    let mut sp = 0usize;
    st_set(&mut masks.stack, 0, active_in);
    masks.active = active_in;
    let mut all_alive = true;
    let mut all_active = active_in.mask_all();
    let mut pc = 0usize;
    let mut back_jumps = 0u32;
    let mut last_shadow = None;

    // Rare block entry/else/exit: one outlined wrapper keeps the shared ten-argument
    // `exec_loop_ctl` out of this frame. The returned word packs target, `sp` and `all_active`.
    macro_rules! loop_ctl {
        ($op:expr) => {{
            let packed =
                exec_loop_ctl_cold(&mut *regs.0, &mut *masks, $op, sp, all_alive, all_active);
            let target = packed as u32;
            sp = ((packed >> 32) & 0xFF) as usize;
            all_active = (packed >> 40) & 1 != 0;
            if target != u32::MAX {
                pc = target as usize;
                continue;
            }
        }};
    }
    // One exit: `discard` or a divergent `return vec4`, with the new lane state handed back.
    macro_rules! exit {
        ($op:expr) => {{
            let state = exec_exit_fast(
                &mut *regs.0,
                &mut *outs,
                &mut *masks,
                $op,
                sp,
                all_alive,
                all_active,
            );
            all_alive = state.all_alive;
            all_active = state.all_active;
            if state.stop {
                break;
            }
        }};
    }

    // `get` keeps every read in bounds, so the loop carries no `panic_bounds_check`.
    while let Some(&op) = fast_ops.get(pc) {
        match op.tag() {
            Tag::Slow => {
                if let Some(&slow) = slow_ops.get(op.imm() as usize) {
                    // Defensive second call site for `exec_uniform_span`; a packed span never
                    // takes this arm, and `wasm-opt -O3` needs two callers to keep it outlined.
                    if let Op::UniformSpan { len } = slow {
                        let len = usize::from(len);
                        if all_active {
                            if let Some(span) = fast_ops.get(pc + 1..pc + 1 + len) {
                                exec_uniform_span(span, ctx.const_pool, &mut *regs.0);
                                pc += 1 + len;
                                continue;
                            }
                        }
                    } else {
                        exec_cold_fast(
                            &mut *regs.0,
                            ctx,
                            &mut *outs,
                            fast_ops,
                            slow_ops,
                            &mut *masks,
                            all_active,
                            op,
                            pc,
                        );
                    }
                }
            }
            Tag::UniformSpan => {
                let len = usize::from(op.imm());
                // The scalar path is only sound on a full batch: a partial mask lets earlier
                // masked writes split the lanes, and the final splat would then overwrite them.
                if all_active {
                    if let Some(span) = fast_ops.get(pc + 1..pc + 1 + len) {
                        exec_uniform_span(span, ctx.const_pool, &mut *regs.0);
                        pc += 1 + len;
                        continue;
                    }
                }
            }
            Tag::ArgDot3VecFmsub
            | Tag::Rsqrt
            | Tag::Not
            | Tag::Select
            | Tag::LoadBuiltin
            | Tag::LoadInput => {
                exec_cold_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    fast_ops,
                    slow_ops,
                    &mut *masks,
                    all_active,
                    op,
                    pc,
                );
            }
            Tag::MulMax | Tag::SubMax | Tag::SubMin | Tag::DivLt | Tag::MaxMin => {
                exec_cold_math_pair(&mut *regs.0, op);
            }
            Tag::MulAddMulAdd => {
                exec_mul_add_mul_add_fast(&mut *regs.0, op);
            }
            Tag::ExitIfCmp => {
                let leaving =
                    masks
                        .active
                        .and(cmp_mask_byte(op.d(), regs.rd(op.ra()), regs.rd(op.rb())));
                let still = regs.rd(op.rc()).andnot(leaving);
                regs.wr(op.rc(), still);
                let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
                let next_active = activate(next, masks.retired, all_alive);
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
            }
            Tag::MaskElseAdd
            | Tag::MaskElseAddPop
            | Tag::MaskPopMaskedAdd
            | Tag::MaskPopIfCmp
            | Tag::EndIfExit
            | Tag::EndIfExitMul
            | Tag::MaskedAddMaskPopMaskedAddLoopEnd
            | Tag::MaskPushMov
            | Tag::MaskPushMov2 => {
                let packed = exec_rare_fast(
                    &mut *regs.0,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                    fast_ops,
                    pc,
                );
                let target = packed as u32;
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                if (packed >> 41) & 1 != 0 {
                    back_jumps += 1;
                    if back_jumps >= super::super::MAX_BACK_JUMPS {
                        break;
                    }
                }
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Tag::Sample => {
                exec_sample_escape_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    slow_ops,
                    op.imm() as usize,
                );
            }
            Tag::Sample2D => {
                exec_sample_2d_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    all_active,
                    op.a(),
                    op.b(),
                    op.c(),
                    op.d(),
                );
            }
            Tag::Sample2DShadow => {
                exec_sample_2d_shadow_dispatch(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    all_active,
                    op,
                    &mut last_shadow,
                );
            }
            Tag::Sample2DLod | Tag::SampleCube | Tag::SampleCubeLod | Tag::TextureSize2D => {
                exec_sampler_other_fast(&mut *regs.0, ctx, &masks.active, all_active, op);
            }
            Tag::TexelFetch2D => {
                exec_texel_fetch_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    all_active,
                    op.ra(),
                    op.rb(),
                    op.rc(),
                    op.d(),
                    op.re(),
                );
            }
            Tag::RareMath | Tag::Trunc | Tag::Mod | Tag::FloorMod => {
                exec_math_fast(&mut *regs.0, ctx, slow_ops, op);
            }
            Tag::BitBin => {
                exec_bitwise_fast(&mut *regs.0, op);
            }
            Tag::IntBin | Tag::IntUn => {
                exec_int_fast(&mut *regs.0, op);
            }
            Tag::LoadRegIndexed => {
                exec_load_reg_indexed(&mut *regs.0, op.a(), op.b(), op.imm(), op.c(), op.d());
            }
            Tag::ArgDot3 => {
                exec_arg_dot3_fast(&mut *regs.0, &masks.active, all_active, op);
            }
            Tag::ArgDot3VecFmsub2 => {
                exec_arg_dot3_vec_fmsub2_fast(&mut *regs.0, &masks.active, all_active, op);
            }
            Tag::ReduceDot3 => {
                exec_reduce_dot3_fast(&mut *regs.0, &masks.active, all_active, op);
            }
            Tag::VecFmsubS => {
                exec_vec_fmsub_s_cold(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::VecSelect => {
                exec_vec_select_cold(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::VecClampS => {
                exec_vec_clamp_s_cold(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::SubMulAdd => {
                exec_sub_mul_add_cold(&mut *regs.0, op);
            }
            Tag::LoadUniformIndexed => {
                exec_load_uniform_indexed(
                    &mut *regs.0,
                    ctx.uniforms,
                    op.a(),
                    op.b(),
                    op.imm(),
                    op.c(),
                    op.d(),
                );
            }
            Tag::UnaryMath => {
                exec_transcendental_fast(&mut *regs.0, &masks.active, op, false);
            }
            Tag::SinCos => {
                exec_transcendental_fast(&mut *regs.0, &masks.active, op, false);
            }
            Tag::BinaryMath => {
                exec_transcendental_fast(&mut *regs.0, &masks.active, op, true);
            }
            Tag::Deriv => {
                exec_deriv_fast(&mut *regs.0, op, ctx.deriv_scale.to_bits());
            }
            Tag::VecLoadInput => {
                exec_vec_load(
                    &mut *regs.0,
                    ctx.inputs,
                    op.ra(),
                    usize::from(op.imm()),
                    op.b(),
                );
            }
            Tag::VecStoreOutput => {
                exec_vec_store(&*regs.0, ctx, &mut *outs, &masks.active, all_active, op);
            }
            Tag::LoadInputStoreOutput => {
                exec_load_input_store_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &masks.active,
                    all_active,
                    op,
                );
            }
            Tag::AddMul
            | Tag::GtGt
            | Tag::SubDivClamp
            | Tag::MulMaskedMulAdd
            | Tag::MaskedAddMaskedMulAdd
            | Tag::MaskPopMaskedAddLoopEnd
            | Tag::OrMaskedClearIf
            | Tag::VecMaskedMov
            | Tag::VecMixS
            | Tag::MulAddUnary
            | Tag::MaskedAdd
            | Tag::MaskPush
            | Tag::IfCmpMov
            | Tag::StoreOutput => {
                let packed = exec_rare_arm(
                    &mut *regs.0,
                    &mut *masks,
                    ctx,
                    &mut *outs,
                    op,
                    sp,
                    all_alive,
                    all_active,
                );
                let target = packed as u32;
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                if (packed >> 41) & 1 != 0 {
                    back_jumps += 1;
                    if back_jumps >= super::super::MAX_BACK_JUMPS {
                        break;
                    }
                }
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Tag::Mov => {
                let v = regs.slot(op.b()).0;
                let dst = usize::from(op.a());
                regs.0[dst].0[0] = v[0];
                regs.0[dst].0[1] = v[1];
                regs.0[dst].0[2] = v[2];
                regs.0[dst].0[3] = v[3];
            }
            Tag::LoadConst => {
                let bits = ctx.const_pool.get(op.imm() as usize).copied().unwrap_or(0);
                *regs.slot_mut(op.a()) = Lane16::splat_f32(f32::from_bits(bits));
            }
            Tag::Add => {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Sub => {
                let v = regs.rd(op.rb()).sub(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Mul => {
                let v = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Div => {
                let v = regs.rd(op.rb()).div(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::MulAdd => {
                let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
                regs.wr(op.ra(), v);
            }
            Tag::Neg => {
                let v = regs.rd(op.rb()).neg();
                regs.wr(op.ra(), v);
            }
            Tag::Min => {
                let v = regs.rd(op.rb()).min(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Max => {
                let v = regs.rd(op.rb()).max(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Clamp => {
                let v = regs.rd(op.rb()).max(regs.rd(op.rc())).min(regs.rd(op.rd()));
                regs.wr(op.ra(), v);
            }
            Tag::Sqrt => {
                let v = regs.rd(op.rb()).sqrt();
                regs.wr(op.ra(), v);
            }
            Tag::SqrtMulMulAdd => {
                exec_sqrt_mul_mul_add_fast(&mut *regs.0, op);
            }
            Tag::Abs => {
                exec_abs_fast(&mut *regs.0, op);
            }
            Tag::Floor => {
                let v = regs.rd(op.rb()).floor();
                regs.wr(op.ra(), v);
            }
            Tag::Fract => {
                exec_fract_fast(&mut *regs.0, op);
            }
            Tag::Dot3 => {
                exec_dot3_fast(&mut *regs.0, op);
            }
            Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => {
                exec_vec3_fast(&mut *regs.0, op);
            }
            Tag::Norm3 => {
                exec_norm3_fast(&mut *regs.0, op);
            }
            Tag::VecBinNorm3 => {
                exec_vec_bin_norm3(&mut *regs.0, op);
            }
            Tag::Dot3Max => {
                exec_dot3_max(&mut *regs.0, op);
            }
            Tag::VecMov => {
                let dst = op.a();
                let src = op.b();
                unroll4!(
                    op.rd(),
                    |i| {
                        let s = usize::from(src.wrapping_add(i as u8));
                        let d = usize::from(dst.wrapping_add(i as u8));
                        let v0 = regs.0[s].0[0];
                        let v1 = regs.0[s].0[1];
                        let v2 = regs.0[s].0[2];
                        let v3 = regs.0[s].0[3];
                        regs.0[d].0[0] = v0;
                        regs.0[d].0[1] = v1;
                        regs.0[d].0[2] = v2;
                        regs.0[d].0[3] = v3;
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
            }
            Tag::VecBin => {
                exec_vec_bin_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecBinS => {
                exec_vec_bin_s_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecBinSMulAddS => {
                exec_vec_bin_s_mul_add_fast(&mut *regs.0, op);
            }
            Tag::VecBinSMulSub => {
                exec_vec_bin_s_mul_sub_fast(&mut *regs.0, op);
            }
            Tag::VecBinSMulMul => {
                exec_vec_bin_s_mul_mul_fast(&mut *regs.0, op);
            }
            Tag::VecFmadd => {
                exec_vec_fmadd_fast(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::VecFmaddS => {
                exec_vec_fmadd_s_fast(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::VecFmaddFloorFract => {
                if op.imm() & 0x8000 != 0 && ((op.imm() >> 8) & 0x7F) <= 4 {
                    exec_vec_fmadd_floor_fract_interleaved(&mut *regs.0, op);
                } else {
                    exec_cold_fast(
                        &mut *regs.0,
                        ctx,
                        &mut *outs,
                        fast_ops,
                        slow_ops,
                        &mut *masks,
                        all_active,
                        op,
                        pc,
                    );
                }
            }
            Tag::VecUn => {
                exec_vec_un_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecMaskedFmaddS => {
                exec_vec_masked_fmadd_s_fast(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::Lt => {
                let v = regs.rd(op.rb()).lt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Le => {
                let v = regs.rd(op.rb()).le(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Gt => {
                let v = regs.rd(op.rb()).gt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Ge => {
                let v = regs.rd(op.rb()).ge(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Eq => {
                let v = regs.rd(op.rb()).eq(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Ne => {
                let v = regs.rd(op.rb()).ne(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Step => {
                let v = regs
                    .rd(op.rc())
                    .ge(regs.rd(op.rb()))
                    .and(Lane16::splat_f32(1.0));
                regs.wr(op.ra(), v);
            }
            Tag::And => {
                let v = regs.rd(op.rb()).and(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Or => {
                let v = regs.rd(op.rb()).or(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::MaskedMov
            | Tag::MaskedMov2
            | Tag::MaskedSub
            | Tag::MaskedMul
            | Tag::MaskedMulAdd
            | Tag::MaskedClearIf => {
                exec_masked_fast(&mut *regs.0, &masks.active, all_active, op);
            }
            Tag::Jump => {
                back_jumps += 1;
                if back_jumps >= super::super::MAX_BACK_JUMPS {
                    break;
                }
                pc = op.imm() as usize;
                continue;
            }
            Tag::LoopPush => {
                let next = loop_cond_mask(
                    st(&masks.stack, sp),
                    st(&masks.stack, 0),
                    mask_from_nonzero(regs.rd(op.ra())),
                );
                let next_active = activate(next, masks.retired, all_alive);
                if !next_active.mask_any() {
                    pc = op.imm() as usize;
                    continue;
                }
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
            }
            Tag::LoopLt => {
                let next = loop_cond_mask(
                    st(&masks.stack, sp),
                    st(&masks.stack, 0),
                    regs.rd(op.ra()).lt(regs.rd(op.rb())),
                );
                let next_active = activate(next, masks.retired, all_alive);
                if !next_active.mask_any() {
                    pc = op.imm() as usize;
                    continue;
                }
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
            }
            Tag::LoopEscapeChain => {
                let int_counter = op.d() != 0;
                let tail_len = if int_counter { 10 } else { 5 };
                if let Some(tail) = fast_ops.get(pc + 1..pc + 1 + tail_len) {
                    let remaining = super::super::MAX_BACK_JUMPS.saturating_sub(back_jumps);
                    let packed = if int_counter {
                        exec_loop_escape_chain::<true>(
                            &mut *regs.0,
                            &mut *masks,
                            op,
                            tail,
                            sp,
                            all_alive,
                            remaining,
                        )
                    } else {
                        exec_loop_escape_chain::<false>(
                            &mut *regs.0,
                            &mut *masks,
                            op,
                            tail,
                            sp,
                            all_alive,
                            remaining,
                        )
                    };
                    let used = packed as u32;
                    back_jumps += used;
                    if used != 0 {
                        all_active = (packed >> 32) & 1 != 0;
                    }
                    if (packed >> 33) & 1 != 0 {
                        break;
                    }
                    pc += tail_len;
                }
            }
            Tag::MaskElse => {
                loop_ctl!(op);
            }
            Tag::ExitIf => {
                loop_ctl!(op);
            }
            Tag::LoopLtAnd => {
                let cond = regs
                    .rd(op.ra())
                    .lt(regs.rd(op.rb()))
                    .and(mask_from_nonzero(regs.rd(op.rc())));
                let next = loop_cond_mask(st(&masks.stack, sp), st(&masks.stack, 0), cond);
                let next_active = if all_alive {
                    next
                } else {
                    next.andnot(masks.retired)
                };
                let any = next_active.mask_any();
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
            }
            Tag::LoopEnd => {
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = if all_alive {
                        parent
                    } else {
                        parent.andnot(masks.retired)
                    };
                    all_active = active.mask_all();
                    masks.active = active;
                }
                back_jumps += 1;
                if back_jumps >= super::super::MAX_BACK_JUMPS {
                    break;
                }
                pc = op.imm() as usize;
                continue;
            }
            Tag::SubMulMaskedAddChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                let packed = exec_sub_mul_masked_add_chain(
                    &mut *regs.0,
                    &mut *masks,
                    op,
                    op2,
                    op3,
                    sp,
                    all_alive,
                );
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                let target = packed as u32;
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
                pc += 2;
            }
            Tag::SubMulAddChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_sub_mul_add_chain(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::VecBinSmoothU => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_vec_bin_smooth_u_chain(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::MulChain3 => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_mul_chain3(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::Vec3SubNorm3 => {
                exec_vec3_sub_norm3(&mut *regs.0, op);
                pc += 2;
            }
            Tag::ScalarSinChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                if all_active {
                    exec_scalar_sin_chain_fast(&mut *regs.0, op, op2);
                } else {
                    exec_scalar_sin_chain_masked(&mut *regs.0, &masks.active, op, op2);
                }
                pc += 1;
            }
            Tag::MulMulAddExitVecBin2 => {
                let packed =
                    exec_mul_mul_add_exit_vec_bin2(&mut *regs.0, &mut *masks, op, sp, all_alive);
                let target = packed as u32;
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Tag::IfCmp => {
                let next = st(&masks.stack, sp).and(cmp_mask_byte(
                    op.c(),
                    regs.rd(op.ra()),
                    regs.rd(op.rb()),
                ));
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                let active = if all_alive {
                    next
                } else {
                    next.andnot(masks.retired)
                };
                let any = active.mask_any();
                all_active = any && active.mask_all();
                masks.active = active;
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
            }
            Tag::MaskPop => {
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = if all_alive {
                        parent
                    } else {
                        parent.andnot(masks.retired)
                    };
                    all_active = active.mask_all();
                    masks.active = active;
                }
            }
            Tag::VecLoadInputReturnVec4 => {
                let state = exec_vec_load_return_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Tag::ReturnVec4 => {
                let src = op.ra();
                if fragment && all_active {
                    // `first_mut` keeps the primary vec4 reachable without a slice bounds check.
                    if let Some(out) = outs.frag.as_mut().and_then(|out| out.first_mut()) {
                        out[0] = regs.rd(src);
                        out[1] = regs.rd(src + 1);
                        out[2] = regs.rd(src + 2);
                        out[3] = regs.rd(src + 3);
                    }
                    break;
                }
                if fragment && sp == 0 && all_alive {
                    merge_frag_return(outs, &regs.0[..], src, &masks.active);
                    break;
                }
                let state = exec_return_vec4_slow(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Tag::Discard => {
                exit!(op);
            }
            Tag::MulFract => {
                exec_mul_fract_fast(&mut *regs.0, op);
            }
            Tag::SubMulAddFast => {
                let b = regs.rd(op.rb());
                let c = regs.rd(op.rc());
                let lo = regs.rd(op.re());
                let t = b.sub(c);
                let v = t.mul_add(lo, c);
                regs.wr(op.ra(), t);
                regs.wr(op.rd(), v);
            }
            Tag::MulAddUnaryMulFract => {
                if (op.imm() >> 8) as u8 == 0x80 && all_active {
                    exec_sin_mul_fract_active(&mut *regs.0, op);
                } else {
                    exec_cold_fast(
                        &mut *regs.0,
                        ctx,
                        &mut *outs,
                        fast_ops,
                        slow_ops,
                        &mut *masks,
                        all_active,
                        op,
                        pc,
                    );
                }
            }
            Tag::SubMul => {
                let t = regs.rd(op.rb()).sub(regs.rd(op.rc()));
                regs.wr(op.ra(), t);
                let b = u16::from(op.imm() as u8);
                let v = regs.rd(op.re()).mul(regs.rd(b));
                regs.wr(op.rd(), v);
            }
            Tag::MulMulAdd => {
                let t = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), t);
                let b = u16::from(op.imm() as u8);
                let v = regs.rd(op.re()).mul_add(regs.rd(b), t);
                regs.wr(op.rd(), v);
            }
            Tag::Mul2 => {
                let (a, b, c, d, e) = (op.ra(), op.rb(), op.rc(), op.rd(), op.re());
                let dst2 = u16::from(op.imm() as u8);
                macro_rules! quad {
                    ($q:expr) => {{
                        let q = $q;
                        let v1 = regs.0[usize::from(b)].0[q].mul(regs.0[usize::from(c)].0[q]);
                        let v2 = regs.0[usize::from(d)].0[q].mul(regs.0[usize::from(e)].0[q]);
                        regs.0[usize::from(a)].0[q] = v1;
                        regs.0[usize::from(dst2)].0[q] = v2;
                    }};
                }
                quad!(0);
                quad!(1);
                quad!(2);
                quad!(3);
            }
            _ => {}
        }
        pc += 1;
    }
    // `discarded` is only written by an exit, which clears `all_alive`, so it is never stale here.
    if all_alive {
        Lane16::all_ones()
    } else {
        Lane16::all_ones().andnot(masks.discarded)
    }
}

#[cfg(test)]
mod loop_escape_tests {
    use super::super::{compile, Tag};
    use super::*;
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{CmpOp, IntBinOp, NullSampler, Op, VecBinOp, MAX_MRT_OUTPUTS};
    use crate::shader::vm::{run_impl, Ctx, FastRegs, LaneMasks, Outs, SliceRegs, FAST_REG_CAP};

    fn mandel_ops() -> Vec<Op> {
        vec![
            Op::LoopLtAnd {
                a: 30,
                b: 8,
                flag: 31,
                exit: 13,
            },
            Op::Mul {
                dst: 32,
                a: 27,
                b: 27,
            },
            Op::MulAdd {
                dst: 33,
                a: 28,
                b: 28,
                c: 32,
            },
            Op::ExitIfCmp {
                op: CmpOp::Gt,
                a: 33,
                b: 9,
                flag: 31,
                skip: 10,
            },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 2,
                dst: 32,
                a: 27,
                b: 27,
            },
            Op::Sub {
                dst: 34,
                a: 32,
                b: 33,
            },
            Op::Mul {
                dst: 32,
                a: 10,
                b: 27,
            },
            Op::MaskedAdd {
                dst: 27,
                a: 34,
                b: 25,
            },
            Op::MaskedMulAdd {
                dst: 28,
                a: 32,
                b: 28,
                c: 26,
            },
            Op::MaskedAdd {
                dst: 29,
                a: 29,
                b: 11,
            },
            Op::MaskPop,
            Op::MaskedAdd {
                dst: 30,
                a: 30,
                b: 11,
            },
            Op::LoopEnd { target: 0 },
        ]
    }

    fn masks() -> [Lane16; 4] {
        let partial = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::mask_from_bools([false, false, true, true]),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        let dead_quad = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        [Lane16::all_ones(), partial, dead_quad, Lane16::zero()]
    }

    fn initial_regs() -> [Lane16; FAST_REG_CAP] {
        let mut regs = [Lane16::zero(); FAST_REG_CAP];
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = Lane16::from_array(core::array::from_fn(|i| {
                ((r * 5 + i * 7) % 23) as f32 / 23.0 - 0.5
            }));
        }
        regs[8] = Lane16::splat_f32(32.0);
        regs[9] = Lane16::splat_f32(4.0);
        regs[10] = Lane16::splat_f32(2.0);
        regs[11] = Lane16::splat_f32(1.0);
        regs[21] = Lane16::splat_f32(1.0);
        regs[25] = Lane16::from_array(core::array::from_fn(|i| {
            ((i * 3) % 11) as f32 / 10.0 - 0.55
        }));
        regs[26] = Lane16::from_array(core::array::from_fn(|i| ((i * 5) % 13) as f32 / 12.0 - 0.5));
        regs[27] = Lane16::zero();
        regs[28] = Lane16::zero();
        regs[29] = Lane16::zero();
        regs[30] = Lane16::zero();
        regs[31] = Lane16::from_array([
            -0.0,
            0.0,
            1.0,
            f32::NAN,
            -1.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e-30,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
        ]);
        regs
    }

    fn assert_parity(ops: &[Op], expect_fused: bool) {
        assert_parity_regs(ops, expect_fused, initial_regs());
    }

    fn assert_parity_regs(ops: &[Op], expect_fused: bool, initial: [Lane16; FAST_REG_CAP]) {
        let mut compiled = Vec::new();
        assert!(compile(ops, &mut compiled), "program lowers");
        assert_eq!(
            compiled.iter().any(|op| op.tag() == Tag::LoopEscapeChain),
            expect_fused,
            "loop fusion expectation"
        );
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        for active in masks() {
            let mut fast_regs = initial;
            let mut wide_regs = initial;
            let mut vert = [Lane16::zero(); 4];
            let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs_fast = Outs {
                vert: Some(&mut vert),
                frag: Some(&mut frag),
            };
            let mut vert_wide = [Lane16::zero(); 4];
            let mut frag_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs_wide = Outs {
                vert: Some(&mut vert_wide),
                frag: Some(&mut frag_wide),
            };
            let mut masks_fast = LaneMasks::new();
            let mut masks_wide = LaneMasks::new();
            let fast_mask = run(
                &compiled,
                ops,
                FastRegs(&mut fast_regs),
                &mut masks_fast,
                &ctx,
                &mut outs_fast,
                active,
            );
            let wide_mask = run_impl(
                SliceRegs(&mut wide_regs[..]),
                &mut masks_wide,
                &ctx,
                &mut outs_wide,
                ops,
                active,
            );
            assert_eq!(
                fast_mask.to_array().map(f32::to_bits),
                wide_mask.to_array().map(f32::to_bits)
            );
            assert_eq!(
                masks_fast.active.to_array().map(f32::to_bits),
                masks_wide.active.to_array().map(f32::to_bits)
            );
            for r in 0..FAST_REG_CAP {
                assert_eq!(
                    fast_regs[r].to_array().map(f32::to_bits),
                    wide_regs[r].to_array().map(f32::to_bits),
                    "register {r} differs"
                );
            }
        }
    }

    #[test]
    fn loop_escape_fusion_matches_wide_registers_for_partial_and_dead_masks() {
        assert_parity(&mandel_ops(), true);
    }

    #[test]
    fn loop_escape_fusion_matches_wide_for_every_count_cmp_and_escape() {
        let cmp_ops = [
            CmpOp::Lt,
            CmpOp::Le,
            CmpOp::Gt,
            CmpOp::Ge,
            CmpOp::Eq,
            CmpOp::Ne,
        ];
        let limits = [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 8.0, 32.0];
        let thresholds = [4.0f32, -1.0, 0.0];
        for &cmp in &cmp_ops {
            let mut ops = mandel_ops();
            if let Op::ExitIfCmp { op, .. } = &mut ops[3] {
                *op = cmp;
            }
            for &limit in &limits {
                for &threshold in &thresholds {
                    let mut initial = initial_regs();
                    initial[8] = Lane16::splat_f32(limit);
                    initial[9] = Lane16::splat_f32(threshold);
                    assert_parity_regs(&ops, true, initial);
                }
            }
        }
    }

    #[test]
    fn loop_escape_fusion_matches_wide_after_retiring_lanes() {
        let mut ops = vec![Op::Discard];
        for op in mandel_ops() {
            ops.push(match op {
                Op::LoopLtAnd { a, b, flag, exit } => Op::LoopLtAnd {
                    a,
                    b,
                    flag,
                    exit: exit + 1,
                },
                Op::ExitIfCmp {
                    op,
                    a,
                    b,
                    flag,
                    skip,
                } => Op::ExitIfCmp {
                    op,
                    a,
                    b,
                    flag,
                    skip: skip + 1,
                },
                Op::LoopEnd { target } => Op::LoopEnd { target: target + 1 },
                other => other,
            });
        }
        assert_parity(&ops, true);
    }

    #[test]
    fn loop_escape_fusion_rejects_mismatched_counter_or_extra_ops() {
        let mut ops = mandel_ops();
        // The loop-end increment writes a different register than the header compares, so the
        // whole-loop fusion must not fire; parity stays exact through the unfused chain.
        if let Op::MaskedAdd { dst, .. } = &mut ops[11] {
            *dst = 35;
        }
        assert_parity(&ops, false);

        let mut ops = mandel_ops();
        // A different accumulator step register still fuses when disjoint; aliasing the counter
        // with the flag must keep it split.
        if let Op::MaskedAdd { dst, .. } = &mut ops[9] {
            *dst = 30;
        }
        assert_parity(&ops, false);
    }

    fn mandel_int_ops(t_reg: u16, u_reg: u16, tmp_reg: u16) -> Vec<Op> {
        vec![
            Op::IntBin {
                op: IntBinOp::LtS,
                dst: t_reg,
                a: 30,
                b: 8,
            },
            Op::And {
                dst: u_reg,
                a: t_reg,
                b: 31,
            },
            Op::LoopPush {
                cond: u_reg,
                exit: 16,
            },
            Op::Mul {
                dst: 32,
                a: 27,
                b: 27,
            },
            Op::MulAdd {
                dst: 33,
                a: 28,
                b: 28,
                c: 32,
            },
            Op::ExitIfCmp {
                op: CmpOp::Gt,
                a: 33,
                b: 9,
                flag: 31,
                skip: 12,
            },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 2,
                dst: 32,
                a: 27,
                b: 27,
            },
            Op::Sub {
                dst: 34,
                a: 32,
                b: 33,
            },
            Op::Mul {
                dst: 32,
                a: 10,
                b: 27,
            },
            Op::MaskedAdd {
                dst: 27,
                a: 34,
                b: 25,
            },
            Op::MaskedMulAdd {
                dst: 28,
                a: 32,
                b: 28,
                c: 26,
            },
            Op::MaskedAdd {
                dst: 29,
                a: 29,
                b: 11,
            },
            Op::MaskPop,
            Op::IntBin {
                op: IntBinOp::Add,
                dst: tmp_reg,
                a: 30,
                b: 12,
            },
            Op::MaskedMov {
                dst: 30,
                src: tmp_reg,
            },
            Op::LoopEnd { target: 0 },
        ]
    }

    fn initial_int_regs(limit: i32) -> [Lane16; FAST_REG_CAP] {
        let mut regs = initial_regs();
        regs[8] = Lane16::splat_u32(limit as u32);
        regs[12] = Lane16::splat_u32(1);
        regs[30] = Lane16::splat_u32(0);
        regs
    }

    #[test]
    fn loop_escape_int_fusion_matches_wide_registers_and_aliasing() {
        let cmp_ops = [
            CmpOp::Lt,
            CmpOp::Le,
            CmpOp::Gt,
            CmpOp::Ge,
            CmpOp::Eq,
            CmpOp::Ne,
        ];
        let limits = [0i32, 1, 2, 3, 4, 5, 8, 32];
        let thresholds = [4.0f32, -1.0, 0.0];
        // Both distinct temps and register-allocator reuse of `ra7`/`ra7n` (32/33) must match.
        for (t_reg, u_reg, tmp_reg) in [(35, 36, 37), (32, 33, 32)] {
            for &cmp in &cmp_ops {
                let mut ops = mandel_int_ops(t_reg, u_reg, tmp_reg);
                if let Op::ExitIfCmp { op, .. } = &mut ops[5] {
                    *op = cmp;
                }
                for &limit in &limits {
                    for &threshold in &thresholds {
                        let mut initial = initial_int_regs(limit);
                        initial[9] = Lane16::splat_f32(threshold);
                        assert_parity_regs(&ops, true, initial);
                    }
                }
            }
        }
        // Cap stop parity: limit above MAX_BACK_JUMPS exercises the stopped == true exit path.
        let mut cap_regs = initial_int_regs((super::super::super::MAX_BACK_JUMPS + 5) as i32);
        cap_regs[9] = Lane16::splat_f32(1e30);
        assert_parity_regs(&mandel_int_ops(32, 33, 32), true, cap_regs);
    }

    #[test]
    fn loop_escape_int_fusion_rejects_aliased_temp_or_bad_step() {
        // Temp aliasing the counter or limit must reject fusion and still match wide.
        assert_parity_regs(&mandel_int_ops(30, 36, 37), false, initial_int_regs(8));
        assert_parity_regs(&mandel_int_ops(35, 8, 37), false, initial_int_regs(8));
        let mut ops = mandel_int_ops(35, 36, 37);
        if let Op::MaskedMov { dst, .. } = &mut ops[14] {
            *dst = 38;
        }
        assert_parity_regs(&ops, false, initial_int_regs(8));
    }

    /// Phase 1 all-active loop leaves the final counter and escaping iterations to the masked
    /// loop: all-active, mixed escape, immediate escape, budget stop and disabled cases.
    #[test]
    fn phase1_all_active_fast_loop_matches_wide() {
        let int_ops = mandel_int_ops(35, 36, 37);
        let u32_lanes = |v: [u32; 4]| {
            Lane16([
                Lane4::from_bits(v),
                Lane4::from_bits(v),
                Lane4::from_bits(v),
                Lane4::from_bits(v),
            ])
        };
        let mut int_cases = Vec::new();
        for (limit, threshold, step) in [
            (32, 1e30, 1),
            (32, 4.0, 1),
            (8, -1.0, 1),
            (8, 1e30, 2),
            (8, 1e30, 0),
            (8, 1e30, -1),
        ] {
            let mut regs = initial_int_regs(limit);
            regs[9] = Lane16::splat_f32(threshold);
            regs[12] = Lane16::splat_u32(step as u32);
            regs[31] = Lane16::splat_f32(1.0);
            int_cases.push(regs);
        }
        let mut budget = initial_int_regs((super::super::super::MAX_BACK_JUMPS + 5) as i32);
        budget[9] = Lane16::splat_f32(1e30);
        budget[31] = Lane16::splat_f32(1.0);
        int_cases.push(budget);
        // A partial initial flag mask keeps Phase 1 off; non-uniform counter, limit and step too.
        let mut partial = initial_int_regs(8);
        partial[9] = Lane16::splat_f32(1e30);
        int_cases.push(partial);
        for (reg, lanes) in [(30, [0, 1, 2, 3]), (12, [1, 2, 1, 1]), (8, [8, 9, 8, 8])] {
            let mut regs = initial_int_regs(8);
            regs[9] = Lane16::splat_f32(1e30);
            regs[31] = Lane16::splat_f32(1.0);
            regs[reg] = u32_lanes(lanes);
            int_cases.push(regs);
        }
        for regs in int_cases {
            assert_parity_regs(&int_ops, true, regs);
        }
        for (limit, threshold, step) in [
            (32.0f32, 1e30, 1.0),
            (32.0, 4.0, 1.0),
            (8.0, -1.0, 1.0),
            (8.0, 1e30, 0.5),
            (8.0, 1e30, 2.0),
            (8.0, 1e30, 0.0),
            (8.0, 1e30, -1.0),
        ] {
            let mut regs = initial_regs();
            regs[8] = Lane16::splat_f32(limit);
            regs[9] = Lane16::splat_f32(threshold);
            regs[11] = Lane16::splat_f32(step);
            regs[31] = Lane16::splat_f32(1.0);
            assert_parity_regs(&mandel_ops(), true, regs);
        }
    }
}

#[cfg(test)]
mod dispatch_arm_tests {
    use super::super::vec_ops::{
        FLAG_MULADD_MUL_LEFT, MARK_ADD_CMP, MARK_ADD_STEP, MARK_CHAIN_MUL, MARK_DIV_CLAMP,
        MARK_DIV_MIX_CHAIN, MARK_MAX_DIV, MARK_MULADD_CHAIN_MUL, MARK_MULADD_DIV, MARK_MULADD_SQRT,
        MARK_MULADD_SQRT3, MARK_MUL_MULADD, MARK_NEG_MAX, MARK_STEP_MUL,
    };
    use super::super::{compile, FastOp, Tag};
    use super::*;
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{
        CmpOp, NullSampler, Op, TextureSampler, VecBinOp, VecUnOp, MAX_MRT_OUTPUTS,
    };
    use crate::shader::vm::{run_impl, Ctx, FastRegs, LaneMasks, Outs, SliceRegs, FAST_REG_CAP};

    fn parity_masks() -> [Lane16; 4] {
        let partial = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::mask_from_bools([false, false, true, true]),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        let dead_quad = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        [Lane16::all_ones(), partial, dead_quad, Lane16::zero()]
    }

    fn initial_regs() -> [Lane16; FAST_REG_CAP] {
        let mut regs = [Lane16::zero(); FAST_REG_CAP];
        for (r, slot) in regs.iter_mut().enumerate() {
            *slot = Lane16::from_array(core::array::from_fn(|i| {
                ((r * 5 + i * 7) % 23) as f32 / 23.0 - 0.5
            }));
        }
        regs[1] = Lane16::from_array([
            0.0,
            -0.0,
            1.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e-30,
            0.5,
            2.0,
            3.0,
            4.0,
            5.0,
            6.0,
            7.0,
            8.0,
        ]);
        regs[2] = Lane16::from_array(core::array::from_fn(|i| {
            if i % 3 == 0 {
                0.0
            } else {
                (i as f32) * 0.25 - 1.0
            }
        }));
        regs[3] = Lane16::from_array(core::array::from_fn(|i| {
            if i == 5 {
                f32::INFINITY
            } else if i == 11 {
                f32::NAN
            } else {
                1.5 - (i as f32) * 0.125
            }
        }));
        regs
    }

    fn check_parity(
        fast_ops: &[FastOp],
        wide_ops: &[Op],
        initial: [Lane16; FAST_REG_CAP],
        fragment: bool,
    ) {
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment,
            deriv_scale: 1.0,
        };
        for active in parity_masks() {
            let mut fast_regs = initial;
            let mut wide_regs = initial;
            let mut vert_fast = [Lane16::zero(); 4];
            let mut frag_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vert_wide = [Lane16::zero(); 4];
            let mut frag_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs_fast = Outs {
                vert: if fragment { None } else { Some(&mut vert_fast) },
                frag: if fragment { Some(&mut frag_fast) } else { None },
            };
            let mut outs_wide = Outs {
                vert: if fragment { None } else { Some(&mut vert_wide) },
                frag: if fragment { Some(&mut frag_wide) } else { None },
            };
            let mut masks_fast = LaneMasks::new();
            let mut masks_wide = LaneMasks::new();
            let fast_mask = run(
                fast_ops,
                wide_ops,
                FastRegs(&mut fast_regs),
                &mut masks_fast,
                &ctx,
                &mut outs_fast,
                active,
            );
            let wide_mask = run_impl(
                SliceRegs(&mut wide_regs[..]),
                &mut masks_wide,
                &ctx,
                &mut outs_wide,
                wide_ops,
                active,
            );
            assert_eq!(
                fast_mask.to_array().map(f32::to_bits),
                wide_mask.to_array().map(f32::to_bits),
                "returned mask differs"
            );
            assert_eq!(
                masks_fast.active.to_array().map(f32::to_bits),
                masks_wide.active.to_array().map(f32::to_bits),
                "active mask differs"
            );
            for r in 0..FAST_REG_CAP {
                assert_eq!(
                    fast_regs[r].to_array().map(f32::to_bits),
                    wide_regs[r].to_array().map(f32::to_bits),
                    "register {r} differs"
                );
            }
            if fragment {
                for slot in 0..MAX_MRT_OUTPUTS {
                    for lane in 0..4 {
                        assert_eq!(
                            frag_fast[slot][lane].to_array().map(f32::to_bits),
                            frag_wide[slot][lane].to_array().map(f32::to_bits),
                            "fragment output slot {slot} lane {lane} differs"
                        );
                    }
                }
            } else {
                for lane in 0..4 {
                    assert_eq!(
                        vert_fast[lane].to_array().map(f32::to_bits),
                        vert_wide[lane].to_array().map(f32::to_bits),
                        "vertex output lane {lane} differs"
                    );
                }
            }
        }
    }

    fn assert_case(ops: &[Op], expected_tags: &[u8], fragment: bool) {
        let mut compiled = Vec::new();
        assert!(compile(ops, &mut compiled), "program lowers: {ops:?}");
        let tags: Vec<u8> = compiled.iter().map(|op| op.tag()).collect();
        for &tag in expected_tags {
            assert!(
                compiled.iter().any(|op| op.tag() == tag),
                "expected tag {tag}, got {tags:?}"
            );
        }
        check_parity(&compiled, ops, initial_regs(), fragment);
    }

    fn assert_op(ops: &[Op], expected_tags: &[u8]) {
        assert_case(ops, expected_tags, true);
    }

    #[test]
    fn empty_program_and_out_of_range_targets_terminate() {
        check_parity(&[], &[], initial_regs(), true);

        // A taken `MaskPush`/`IfCmpMov`/`MaskPopMaskedAddLoopEnd` branch whose target is past
        // the end of the stream must terminate cleanly and match the wide interpreter.
        let mut branch_init = initial_regs();
        branch_init[1] = Lane16::zero();
        let fast = [FastOp::new(Tag::MaskPush, 1, 0, 0, 0, 0, u16::MAX)];
        let wide = [Op::MaskPush {
            cond: 1,
            skip: u32::MAX,
        }];
        check_parity(&fast, &wide, branch_init, true);

        let mut cmp_init = initial_regs();
        cmp_init[1] = Lane16::splat_f32(1.0);
        cmp_init[2] = Lane16::splat_f32(0.0);
        let fast = [FastOp::new(
            Tag::IfCmpMov,
            1,
            2,
            CmpOp::Lt as u8,
            3,
            4,
            u16::MAX,
        )];
        let wide = [
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 1,
                b: 2,
                skip: u32::MAX,
            },
            Op::MaskedMov { dst: 3, src: 4 },
        ];
        check_parity(&fast, &wide, cmp_init, true);
        let mut cmp_init = initial_regs();
        cmp_init[1] = Lane16::splat_f32(0.0);
        cmp_init[2] = Lane16::splat_f32(1.0);
        check_parity(&fast, &wide, cmp_init, true);

        let fast = [FastOp::new(
            Tag::MaskPopMaskedAddLoopEnd,
            3,
            1,
            2,
            0,
            0,
            u16::MAX,
        )];
        let wide = [
            Op::MaskPop,
            Op::MaskedAdd { dst: 3, a: 1, b: 2 },
            Op::LoopEnd { target: u32::MAX },
        ];
        check_parity(&fast, &wide, initial_regs(), true);

        let fast = [
            FastOp::new(Tag::MaskPush, 1, 0, 0, 0, 0, 2),
            FastOp::new(Tag::MaskPopMaskedAddLoopEnd, 3, 1, 2, 0, 0, u16::MAX),
        ];
        let wide = [
            Op::MaskPush { cond: 1, skip: 4 },
            Op::MaskPop,
            Op::MaskedAdd { dst: 3, a: 1, b: 2 },
            Op::LoopEnd { target: u32::MAX },
        ];
        check_parity(&fast, &wide, initial_regs(), true);
    }

    #[test]
    fn moved_rare_arms_match_wide_for_masks_aliases_and_specials() {
        let cases: Vec<(Vec<Op>, Vec<u8>)> = vec![
            (
                vec![
                    Op::Add {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::Mul {
                        dst: 11,
                        a: 3,
                        b: 4,
                    },
                ],
                vec![Tag::AddMul],
            ),
            (
                vec![
                    Op::Add {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::Mul {
                        dst: 11,
                        a: 10,
                        b: 4,
                    },
                ],
                vec![Tag::AddMul],
            ),
            (
                vec![
                    Op::Gt {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::Gt {
                        dst: 11,
                        a: 3,
                        b: 4,
                    },
                ],
                vec![Tag::GtGt],
            ),
            (
                vec![
                    Op::Sub {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::Div {
                        dst: 11,
                        a: 10,
                        b: 3,
                    },
                    Op::Clamp {
                        dst: 10,
                        x: 11,
                        lo: 4,
                        hi: 5,
                    },
                ],
                vec![Tag::SubDivClamp],
            ),
            (
                vec![
                    Op::Mul {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::MaskedMulAdd {
                        dst: 11,
                        a: 3,
                        b: 4,
                        c: 5,
                    },
                ],
                vec![Tag::MulMaskedMulAdd],
            ),
            (
                vec![
                    Op::MaskedAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::MaskedMulAdd {
                        dst: 11,
                        a: 3,
                        b: 4,
                        c: 5,
                    },
                ],
                vec![Tag::MaskedAddMaskedMulAdd],
            ),
            (
                vec![
                    Op::MaskedAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::MaskedMulAdd {
                        dst: 10,
                        a: 3,
                        b: 10,
                        c: 4,
                    },
                ],
                vec![Tag::MaskedAddMaskedMulAdd],
            ),
            (
                vec![
                    Op::MaskPush { cond: 1, skip: 4 },
                    Op::MaskPop,
                    Op::MaskedAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::LoopEnd { target: 4 },
                ],
                vec![Tag::MaskPush, Tag::MaskPopMaskedAddLoopEnd],
            ),
            (
                vec![
                    Op::MaskPop,
                    Op::MaskedAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::LoopEnd { target: 3 },
                ],
                vec![Tag::MaskPopMaskedAddLoopEnd],
            ),
            (
                vec![
                    Op::Or {
                        dst: 10,
                        a: 1,
                        b: 2,
                    },
                    Op::MaskedClearIf { dst: 11, cond: 3 },
                ],
                vec![Tag::OrMaskedClearIf],
            ),
            (
                vec![
                    Op::MulAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                        c: 3,
                    },
                    Op::Sin { dst: 11, src: 10 },
                ],
                vec![Tag::MulAddUnary],
            ),
            (
                vec![
                    Op::MulAdd {
                        dst: 10,
                        a: 1,
                        b: 2,
                        c: 3,
                    },
                    Op::Exp2 { dst: 11, src: 5 },
                ],
                vec![Tag::MulAddUnary],
            ),
            (
                vec![
                    Op::IfCmp {
                        op: CmpOp::Lt,
                        a: 1,
                        b: 2,
                        skip: 2,
                    },
                    Op::MaskedMov { dst: 10, src: 3 },
                    Op::MaskPop,
                ],
                vec![Tag::IfCmpMov],
            ),
            (
                vec![
                    Op::MaskPush { cond: 1, skip: 2 },
                    Op::MaskPop,
                    Op::Mov { dst: 10, src: 1 },
                ],
                vec![Tag::MaskPush],
            ),
            (
                vec![Op::VecMaskedMov {
                    count: 3,
                    dst: 10,
                    src: 5,
                }],
                vec![Tag::VecMaskedMov],
            ),
            (
                vec![Op::VecMaskedMov {
                    count: 3,
                    dst: 5,
                    src: 6,
                }],
                vec![Tag::VecMaskedMov],
            ),
            (
                vec![Op::VecMixS {
                    dst: 10,
                    a: 5,
                    b: 6,
                    t: 1,
                    count: 3,
                }],
                vec![Tag::VecMixS],
            ),
            (
                vec![
                    Op::VecFmaddS {
                        count: 3,
                        dst: 10,
                        a: 5,
                        s: 1,
                        c: 6,
                    },
                    Op::VecUn {
                        op: VecUnOp::Floor,
                        count: 3,
                        dst: 13,
                        src: 10,
                    },
                    Op::VecUn {
                        op: VecUnOp::Fract,
                        count: 3,
                        dst: 16,
                        src: 10,
                    },
                ],
                vec![Tag::VecFmaddFloorFract],
            ),
            (
                vec![
                    Op::VecFmaddS {
                        count: 2,
                        dst: 10,
                        a: 5,
                        s: 1,
                        c: 6,
                    },
                    Op::VecUn {
                        op: VecUnOp::Floor,
                        count: 2,
                        dst: 11,
                        src: 10,
                    },
                    Op::VecUn {
                        op: VecUnOp::Fract,
                        count: 2,
                        dst: 13,
                        src: 10,
                    },
                ],
                vec![Tag::VecFmaddFloorFract],
            ),
            (
                vec![
                    Op::StoreOutput { slot: 0, src: 1 },
                    Op::StoreOutput { slot: 3, src: 2 },
                    Op::StoreOutput { slot: 4, src: 3 },
                ],
                vec![Tag::StoreOutput],
            ),
        ];
        for (ops, tags) in cases {
            assert_case(&ops, &tags, true);
        }
        assert_case(
            &[
                Op::StoreOutput { slot: 0, src: 1 },
                Op::StoreOutput { slot: 3, src: 2 },
            ],
            &[Tag::StoreOutput],
            false,
        );
    }

    #[test]
    fn direct_arms_and_vector_helpers_match_wide() {
        let scalar_cases: Vec<(Op, Vec<u8>)> = vec![
            (Op::Mov { dst: 1, src: 1 }, vec![Tag::Mov]),
            (Op::Mov { dst: 10, src: 1 }, vec![Tag::Mov]),
            (
                Op::Add {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                vec![Tag::Add],
            ),
            (
                Op::Sub {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                vec![Tag::Sub],
            ),
            (
                Op::Mul {
                    dst: 10,
                    a: 1,
                    b: 1,
                },
                vec![Tag::Mul],
            ),
            (
                Op::MulAdd {
                    dst: 10,
                    a: 1,
                    b: 2,
                    c: 3,
                },
                vec![Tag::MulAdd],
            ),
            (
                Op::Div {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                vec![Tag::Div],
            ),
            (
                Op::Min {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                vec![Tag::Min],
            ),
            (
                Op::Max {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                vec![Tag::Max],
            ),
            (
                Op::Clamp {
                    dst: 10,
                    x: 1,
                    lo: 2,
                    hi: 3,
                },
                vec![Tag::Clamp],
            ),
            (Op::Neg { dst: 10, src: 1 }, vec![Tag::Neg]),
            (Op::Sqrt { dst: 10, src: 2 }, vec![Tag::Sqrt]),
            (Op::Floor { dst: 10, src: 1 }, vec![Tag::Floor]),
            (Op::Abs { dst: 10, src: 1 }, vec![Tag::Abs]),
            (Op::Fract { dst: 10, src: 1 }, vec![Tag::Fract]),
            (
                Op::Step {
                    dst: 10,
                    edge: 2,
                    x: 1,
                },
                vec![Tag::Step],
            ),
            (Op::MaskedAdd { dst: 1, a: 1, b: 2 }, vec![Tag::MaskedAdd]),
            (Op::MaskedAdd { dst: 2, a: 1, b: 2 }, vec![Tag::MaskedAdd]),
        ];
        for (op, tags) in scalar_cases {
            assert_op(&[op], &tags);
        }
        for op in [
            Op::Lt {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Le {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Gt {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Ge {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Eq {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Ne {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::And {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Or {
                dst: 10,
                a: 1,
                b: 2,
            },
        ] {
            let tag = match op {
                Op::Lt { .. } => Tag::Lt,
                Op::Le { .. } => Tag::Le,
                Op::Gt { .. } => Tag::Gt,
                Op::Ge { .. } => Tag::Ge,
                Op::Eq { .. } => Tag::Eq,
                Op::Ne { .. } => Tag::Ne,
                Op::And { .. } => Tag::And,
                _ => Tag::Or,
            };
            assert_op(&[op], &[tag]);
        }

        let bin_ops = [
            VecBinOp::Add,
            VecBinOp::Sub,
            VecBinOp::Mul,
            VecBinOp::Div,
            VecBinOp::Min,
            VecBinOp::Max,
            VecBinOp::Step,
            VecBinOp::SubR,
            VecBinOp::DivR,
        ];
        for op in bin_ops {
            assert_op(
                &[Op::VecBinS {
                    op,
                    count: 3,
                    dst: 10,
                    a: 5,
                    s: 1,
                }],
                &[Tag::VecBinS],
            );
            assert_op(
                &[Op::VecBin {
                    op,
                    count: 3,
                    dst: 10,
                    a: 5,
                    b: 6,
                }],
                &[Tag::VecBin],
            );
        }
        assert_op(
            &[Op::VecBinS {
                op: VecBinOp::Mul,
                count: 5,
                dst: 10,
                a: 5,
                s: 1,
            }],
            &[Tag::VecBinS],
        );
        assert_op(
            &[Op::VecBin {
                op: VecBinOp::Add,
                count: 5,
                dst: 10,
                a: 5,
                b: 6,
            }],
            &[Tag::VecBin],
        );
        assert_op(
            &[Op::VecBinS {
                op: VecBinOp::Sub,
                count: 3,
                dst: 10,
                a: 5,
                s: 11,
            }],
            &[Tag::VecBinS],
        );

        let un_ops = [
            VecUnOp::Neg,
            VecUnOp::Abs,
            VecUnOp::Sqrt,
            VecUnOp::Floor,
            VecUnOp::Fract,
            VecUnOp::Exp,
            VecUnOp::Exp2,
            VecUnOp::Sin,
            VecUnOp::Cos,
        ];
        for op in un_ops {
            assert_op(
                &[Op::VecUn {
                    op,
                    count: 3,
                    dst: 10,
                    src: 5,
                }],
                &[Tag::VecUn],
            );
        }
        assert_op(
            &[Op::VecUn {
                op: VecUnOp::Floor,
                count: 5,
                dst: 10,
                src: 5,
            }],
            &[Tag::VecUn],
        );

        let vector_cases: Vec<(Op, Vec<u8>)> = vec![
            (
                Op::VecMov {
                    count: 3,
                    dst: 10,
                    src: 5,
                },
                vec![Tag::VecMov],
            ),
            (
                Op::VecMov {
                    count: 3,
                    dst: 5,
                    src: 6,
                },
                vec![Tag::VecMov],
            ),
            (
                Op::VecMaskedMov {
                    count: 3,
                    dst: 10,
                    src: 5,
                },
                vec![Tag::VecMaskedMov],
            ),
            (
                Op::VecFmaddS {
                    count: 3,
                    dst: 10,
                    a: 5,
                    s: 1,
                    c: 6,
                },
                vec![Tag::VecFmaddS],
            ),
            (
                Op::VecFmaddS {
                    count: 5,
                    dst: 10,
                    a: 5,
                    s: 1,
                    c: 6,
                },
                vec![Tag::VecFmaddS],
            ),
            (
                Op::VecFmaddS {
                    count: 2,
                    dst: 10,
                    a: 5,
                    s: 10,
                    c: 6,
                },
                vec![Tag::VecFmaddS],
            ),
            (
                Op::VecFmsubS {
                    count: 3,
                    dst: 10,
                    a: 5,
                    s: 1,
                    c: 6,
                },
                vec![Tag::VecFmsubS],
            ),
            (
                Op::VecSelect {
                    count: 3,
                    dst: 10,
                    cond: 1,
                    t: 5,
                    f: 6,
                },
                vec![Tag::VecSelect],
            ),
            (
                Op::VecClampS {
                    dst: 10,
                    src: 5,
                    lo: 1,
                    hi: 2,
                    count: 3,
                },
                vec![Tag::VecClampS],
            ),
            (
                Op::VecMixS {
                    dst: 10,
                    a: 5,
                    b: 6,
                    t: 1,
                    count: 3,
                },
                vec![Tag::VecMixS],
            ),
            (
                Op::VecFmadd {
                    count: 3,
                    dst: 10,
                    a: 5,
                    b: 6,
                    c: 7,
                },
                vec![Tag::VecFmadd],
            ),
            (
                Op::VecMaskedFmaddS {
                    count: 3,
                    dst: 10,
                    a: 5,
                    s: 1,
                    c: 6,
                },
                vec![Tag::VecMaskedFmaddS],
            ),
            (
                Op::LoadRegIndexed {
                    dst: 10,
                    base: 20,
                    idx: 1,
                    stride: 2,
                    len: 3,
                },
                vec![Tag::LoadRegIndexed],
            ),
            (
                Op::LoadRegIndexed {
                    dst: 10,
                    base: 20,
                    idx: 1,
                    stride: 2,
                    len: 0,
                },
                vec![Tag::LoadRegIndexed],
            ),
            (
                Op::ArgDot3 {
                    dst: 10,
                    dir: 20,
                    base: 30,
                    score: u16::MAX,
                    count: 4,
                    cmp: CmpOp::Gt,
                },
                vec![Tag::ArgDot3],
            ),
            (
                Op::ArgDot3 {
                    dst: 10,
                    dir: 20,
                    base: 30,
                    score: 40,
                    count: 3,
                    cmp: CmpOp::Lt,
                },
                vec![Tag::ArgDot3],
            ),
            (
                Op::ReduceDot3 {
                    dst: 10,
                    dir: 20,
                    base: 30,
                    count: 4,
                    is_min: false,
                },
                vec![Tag::ReduceDot3],
            ),
            (
                Op::ReduceDot3 {
                    dst: 10,
                    dir: 20,
                    base: 30,
                    count: 3,
                    is_min: true,
                },
                vec![Tag::ReduceDot3],
            ),
        ];
        for (op, tags) in vector_cases {
            assert_op(&[op], &tags);
        }
        // `Sub` alone is not the fused arm; pair it with a non-fast `MulAdd` to hit it.
        assert_op(
            &[
                Op::Sub {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                Op::MulAdd {
                    dst: 11,
                    a: 3,
                    b: 4,
                    c: 5,
                },
            ],
            &[Tag::SubMulAdd],
        );
        assert_op(
            &[
                Op::Sub {
                    dst: 10,
                    a: 1,
                    b: 2,
                },
                Op::MulAdd {
                    dst: 11,
                    a: 10,
                    b: 4,
                    c: 5,
                },
            ],
            &[Tag::SubMulAdd],
        );
    }

    #[test]
    fn pow3s_fusion_matches_wide_and_negative_controls() {
        let pow = |dst, a, b| Op::Pow { dst, a, b };
        let mut initial = initial_regs();
        initial[0] = Lane16::from_array([
            0.0,
            -0.0,
            1.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e-30,
            0.5,
            2.0,
            3.0,
            4.0,
            5.0,
            6.0,
            7.0,
            8.0,
        ]);
        initial[3] = Lane16::splat_f32(0.454_545_44);
        let ops = vec![pow(4, 0, 3), pow(5, 1, 3), pow(6, 2, 3)];
        let mut compiled = Vec::new();
        assert!(compile(&ops, &mut compiled), "pow window compiles");
        assert_eq!(compiled.len(), 1, "three pows fuse into one op");
        assert_eq!(compiled[0].tag(), Tag::BinaryMath);
        assert_eq!(compiled[0].e(), 3);
        check_parity(&compiled, &ops, initial, true);

        let mut varied = initial_regs();
        varied[0] = initial[0];
        let ops = vec![pow(4, 0, 3), pow(5, 1, 3), pow(6, 2, 3)];
        let mut compiled = Vec::new();
        assert!(compile(&ops, &mut compiled), "varied exponent compiles");
        assert_eq!(compiled.len(), 1);
        check_parity(&compiled, &ops, varied, true);

        let in_place = vec![pow(4, 4, 3), pow(5, 5, 3), pow(6, 6, 3)];
        let mut compiled = Vec::new();
        assert!(compile(&in_place, &mut compiled));
        assert_eq!(compiled.len(), 1);
        check_parity(&compiled, &in_place, initial_regs(), true);

        for ops in [
            vec![pow(4, 0, 3), pow(5, 1, 4), pow(6, 2, 3)],
            vec![pow(4, 0, 3), pow(6, 1, 3), pow(7, 2, 3)],
            vec![pow(4, 0, 5), pow(5, 1, 5), pow(6, 2, 5)],
            vec![pow(4, 6, 3), pow(5, 7, 3), pow(6, 8, 3)],
        ] {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled), "{ops:?} compiles");
            assert_eq!(compiled.len(), 3, "{ops:?} stays split");
            assert!(compiled.iter().all(|op| op.e() == 0));
            check_parity(&compiled, &ops, initial_regs(), true);
        }
    }

    #[test]
    fn sub_abs_max_fusion_matches_wide_and_negative_controls() {
        let sub = |dst, a, b| Op::Sub { dst, a, b };
        let abs = |dst, src| Op::Abs { dst, src };
        let max = |dst, a, b| Op::Max { dst, a, b };
        let cases = vec![
            vec![sub(4, 0, 1), abs(5, 4), max(6, 5, 2)],
            vec![sub(4, 0, 1), abs(5, 4), max(6, 2, 5)],
            vec![sub(4, 0, 1), abs(4, 4), max(6, 4, 2)],
            vec![sub(4, 0, 1), abs(5, 4), max(4, 5, 2)],
            vec![sub(4, 0, 1), abs(5, 4), max(6, 4, 5)],
            vec![sub(4, 0, 1), abs(5, 4), max(5, 5, 2)],
        ];
        for ops in cases {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled), "{ops:?} compiles");
            assert_eq!(compiled.len(), 1, "{ops:?} fuses");
            assert_eq!(compiled[0].tag(), Tag::MaxMin);
            assert_ne!(compiled[0].imm() & 0x100, 0, "{ops:?} marker");
            check_parity(&compiled, &ops, initial_regs(), true);
        }
        for ops in [
            vec![sub(4, 0, 1), abs(5, 6), max(7, 5, 2)],
            vec![sub(4, 0, 1), abs(5, 4), max(6, 0, 2)],
        ] {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled));
            assert_eq!(compiled.len(), 3, "{ops:?} stays split");
            check_parity(&compiled, &ops, initial_regs(), true);
        }
    }

    #[test]
    fn compare_or_fusion_matches_wide_and_negative_controls() {
        let lt = |dst, a, b| Op::Lt { dst, a, b };
        let gt = |dst, a, b| Op::Gt { dst, a, b };
        let or = |dst, a, b| Op::Or { dst, a, b };
        let ranges = vec![
            vec![lt(4, 0, 1), gt(5, 0, 2), or(6, 4, 5)],
            vec![lt(4, 0, 1), gt(5, 0, 2), or(6, 5, 4)],
            vec![lt(4, 0, 1), gt(5, 0, 2), or(4, 4, 5)],
            vec![lt(4, 0, 1), gt(5, 0, 2), or(5, 4, 5)],
        ];
        for ops in ranges {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled), "{ops:?} compiles");
            assert_eq!(compiled.len(), 1, "{ops:?} fuses");
            assert_eq!(compiled[0].tag(), Tag::DivLt);
            assert_eq!(compiled[0].imm() >> 8, 0x01);
            check_parity(&compiled, &ops, initial_regs(), true);
        }
        let pairs = vec![
            (vec![lt(4, 0, 1), or(5, 3, 4)], 0x02),
            (vec![gt(4, 0, 1), or(5, 3, 4)], 0x03),
            (vec![lt(4, 0, 1), or(5, 4, 3)], 0x02),
            (vec![gt(4, 0, 1), or(5, 4, 4)], 0x03),
        ];
        for (ops, marker) in pairs {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled), "{ops:?} compiles");
            assert_eq!(compiled.len(), 1, "{ops:?} fuses");
            assert_eq!(compiled[0].tag(), Tag::DivLt);
            assert_eq!(compiled[0].imm() >> 8, marker);
            check_parity(&compiled, &ops, initial_regs(), true);
        }
        // The range form rejects different operands, aliased destinations and a write to the
        // compare's input, but the trailing `Gt`+`Or` pair may still fuse on its own.
        for ops in [
            vec![lt(4, 0, 1), gt(5, 1, 2), or(6, 4, 5)],
            vec![lt(4, 0, 1), gt(5, 0, 4), or(6, 4, 5)],
            vec![lt(4, 0, 1), gt(4, 0, 2), or(6, 4, 5)],
        ] {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled));
            assert_eq!(compiled.len(), 2, "{ops:?} keeps the range split");
            assert_eq!(compiled[1].tag(), Tag::DivLt);
            assert_eq!(compiled[1].imm() >> 8, 0x03);
            check_parity(&compiled, &ops, initial_regs(), true);
        }
        for ops in [
            vec![lt(4, 0, 1), gt(5, 0, 2), or(6, 4, 3)],
            vec![lt(4, 0, 1), or(5, 3, 2)],
        ] {
            let mut compiled = Vec::new();
            assert!(compile(&ops, &mut compiled));
            assert_eq!(compiled.len(), ops.len(), "{ops:?} stays split");
            check_parity(&compiled, &ops, initial_regs(), true);
        }
    }

    #[test]
    fn existing_div_lt_and_max_min_markers_stay_clear() {
        let ops = vec![
            Op::Div { dst: 4, a: 0, b: 1 },
            Op::Lt { dst: 5, a: 0, b: 2 },
        ];
        let mut compiled = Vec::new();
        assert!(compile(&ops, &mut compiled));
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].tag(), Tag::DivLt);
        assert_eq!(compiled[0].imm() >> 8, 0);
        check_parity(&compiled, &ops, initial_regs(), true);

        let ops = vec![
            Op::Max { dst: 4, a: 0, b: 1 },
            Op::Min { dst: 5, a: 1, b: 2 },
        ];
        let mut compiled = Vec::new();
        assert!(compile(&ops, &mut compiled));
        assert_eq!(compiled.len(), 1);
        assert_eq!(compiled[0].tag(), Tag::MaxMin);
        assert_eq!(compiled[0].imm() & 0x100, 0);
        check_parity(&compiled, &ops, initial_regs(), true);
    }

    fn compiled_case(ops: &[Op]) -> Vec<FastOp> {
        let mut compiled = Vec::new();
        assert!(compile(ops, &mut compiled), "compiles: {ops:?}");
        compiled
    }

    fn assert_marked(ops: &[Op], len: usize, tag: u8, imm_mask: u16, imm: u16) -> Vec<FastOp> {
        let fast = compiled_case(ops);
        assert_eq!(fast.len(), len, "{ops:?} lowers to {fast:?}");
        assert_eq!(fast[0].tag(), tag, "{ops:?}");
        assert_eq!(fast[0].imm() & imm_mask, imm, "{ops:?}");
        check_parity(&fast, ops, initial_regs(), true);
        fast
    }

    #[test]
    #[rustfmt::skip]
    fn marked_math_pair_fusions_match_wide_and_negative_controls() {
        let ma_sqrt = vec![
            Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
            Op::Sqrt { dst: 11, src: 10 },
        ];
        assert_marked(&ma_sqrt, 1, Tag::SubMin, 0xFFFF, MARK_MULADD_SQRT);
        assert_marked(
            &[
                Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
                Op::Sqrt { dst: 11, src: 4 },
            ],
            2,
            Tag::MulAdd,
            0,
            0,
        );

        for (a, b, flag) in [(10u16, 3u16, 1u16), (3u16, 10u16, 0u16)] {
            let ops = vec![
                Op::Step { dst: 10, edge: 1, x: 2 },
                Op::Mul { dst: 11, a, b },
            ];
            assert_marked(&ops, 1, Tag::SubMin, 0xFFFF, MARK_STEP_MUL | flag);
        }
        let ops = vec![
            Op::Step { dst: 10, edge: 1, x: 2 },
            Op::Mul { dst: 11, a: 10, b: 10 },
        ];
        assert_marked(&ops, 1, Tag::SubMin, 0xFFFF, MARK_STEP_MUL | 1);
        assert_marked(
            &[
                Op::Step { dst: 10, edge: 1, x: 2 },
                Op::Mul { dst: 11, a: 3, b: 4 },
            ],
            2,
            Tag::Step,
            0,
            0,
        );

        for (other, left, gt) in [
            (3u16, 1u16, 1u16),
            (3u16, 0u16, 1u16),
            (3u16, 1u16, 0u16),
            (3u16, 0u16, 0u16),
        ] {
            let (a, b) = if left != 0 { (10, other) } else { (other, 10) };
            let cmp = if gt != 0 {
                Op::Gt { dst: 11, a, b }
            } else {
                Op::Lt { dst: 11, a, b }
            };
            let ops = vec![Op::Add { dst: 10, a: 1, b: 2 }, cmp];
            assert_marked(&ops, 1, Tag::SubMin, 0xFFFF, MARK_ADD_CMP | left | (gt << 1));
        }
        assert_marked(
            &[
                Op::Add { dst: 10, a: 1, b: 2 },
                Op::Gt { dst: 11, a: 3, b: 4 },
            ],
            2,
            Tag::Add,
            0,
            0,
        );
    }

    #[test]
    #[rustfmt::skip]
    fn marked_chain_mul_neg_max_and_add_step_match_wide() {
        for (left, flag) in [(true, 1u16), (false, 0u16)] {
            let second = if left {
                Op::Mul { dst: 11, a: 10, b: 3 }
            } else {
                Op::Mul { dst: 11, a: 3, b: 10 }
            };
            let ops = vec![Op::Mul { dst: 10, a: 1, b: 2 }, second];
            assert_marked(&ops, 1, Tag::SubMax, 0xFFFF, MARK_CHAIN_MUL | flag);
        }
        assert_marked(
            &[
                Op::Mul { dst: 10, a: 1, b: 2 },
                Op::Mul { dst: 11, a: 3, b: 4 },
            ],
            1,
            Tag::Mul2,
            0,
            0,
        );
        assert_marked(
            &[
                Op::Mul { dst: 10, a: 1, b: 2 },
                Op::Mul { dst: 10, a: 10, b: 3 },
            ],
            1,
            Tag::SubMax,
            0xFFFF,
            MARK_CHAIN_MUL | 1,
        );

        for (first, flag) in [(true, 1u16), (false, 0u16)] {
            let mx = if first {
                Op::Max { dst: 11, a: 10, b: 3 }
            } else {
                Op::Max { dst: 11, a: 3, b: 10 }
            };
            let ops = vec![Op::Neg { dst: 10, src: 1 }, mx];
            assert_marked(&ops, 1, Tag::SubMax, 0xFFFF, MARK_NEG_MAX | flag);
        }
        assert_marked(
            &[
                Op::Neg { dst: 10, src: 1 },
                Op::Max { dst: 11, a: 3, b: 4 },
            ],
            2,
            Tag::Neg,
            0,
            0,
        );

        for (edge, flag) in [(true, 1u16), (false, 0u16)] {
            let step = if edge {
                Op::Step { dst: 11, edge: 10, x: 3 }
            } else {
                Op::Step { dst: 11, edge: 3, x: 10 }
            };
            let ops = vec![Op::Add { dst: 10, a: 1, b: 2 }, step];
            assert_marked(&ops, 1, Tag::SubMax, 0xFFFF, MARK_ADD_STEP | flag);
        }
        assert_marked(
            &[
                Op::Add { dst: 10, a: 1, b: 2 },
                Op::Step { dst: 11, edge: 3, x: 4 },
            ],
            2,
            Tag::Add,
            0,
            0,
        );
    }

    #[test]
    #[rustfmt::skip]
    fn marked_div_clamp_and_muladd_div_match_wide() {
        let div_clamp = vec![
            Op::Div { dst: 10, a: 1, b: 2 },
            Op::Clamp { dst: 11, x: 10, lo: 3, hi: 4 },
        ];
        assert_marked(&div_clamp, 1, Tag::MaxMin, 0xFF00, MARK_DIV_CLAMP);
        let alias_lo = vec![
            Op::Div { dst: 10, a: 1, b: 2 },
            Op::Clamp { dst: 11, x: 10, lo: 10, hi: 4 },
        ];
        assert_marked(&alias_lo, 1, Tag::MaxMin, 0xFF00, MARK_DIV_CLAMP);
        let alias_hi = vec![
            Op::Div { dst: 10, a: 1, b: 2 },
            Op::Clamp { dst: 11, x: 10, lo: 3, hi: 10 },
        ];
        assert_marked(&alias_hi, 1, Tag::MaxMin, 0xFF00, MARK_DIV_CLAMP);
        let alias_dst = vec![
            Op::Div { dst: 10, a: 1, b: 2 },
            Op::Clamp { dst: 2, x: 10, lo: 3, hi: 4 },
        ];
        assert_marked(&alias_dst, 1, Tag::MaxMin, 0xFF00, MARK_DIV_CLAMP);
        assert_marked(
            &[
                Op::Div { dst: 10, a: 1, b: 2 },
                Op::Clamp { dst: 11, x: 3, lo: 4, hi: 5 },
            ],
            2,
            Tag::Div,
            0,
            0,
        );

        let ma_div = vec![
            Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
            Op::Div { dst: 11, a: 4, b: 10 },
        ];
        assert_marked(&ma_div, 1, Tag::MaxMin, 0xFF00, MARK_MULADD_DIV);
        let ma_div_alias = vec![
            Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
            Op::Div { dst: 11, a: 10, b: 10 },
        ];
        assert_marked(&ma_div_alias, 1, Tag::MaxMin, 0xFF00, MARK_MULADD_DIV);
        assert_marked(
            &[
                Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
                Op::Div { dst: 11, a: 4, b: 5 },
            ],
            2,
            Tag::MulAdd,
            0,
            0,
        );
    }

    #[test]
    #[rustfmt::skip]
    fn marked_max_div_and_muladd_mul_match_wide() {
        let max_div = vec![
            Op::Max { dst: 10, a: 1, b: 2 },
            Op::Div { dst: 11, a: 3, b: 10 },
        ];
        assert_marked(&max_div, 1, Tag::DivLt, 0xFF00, MARK_MAX_DIV);
        assert_marked(
            &[
                Op::Max { dst: 10, a: 1, b: 2 },
                Op::Div { dst: 11, a: 3, b: 4 },
            ],
            2,
            Tag::Max,
            0,
            0,
        );

        for (second, flag) in [
            (Op::Mul { dst: 11, a: 10, b: 4 }, FLAG_MULADD_MUL_LEFT),
            (Op::Mul { dst: 11, a: 4, b: 10 }, 0),
        ] {
            let ops = vec![Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 }, second];
            assert_marked(
                &ops,
                1,
                Tag::MaxMin,
                0xFF00,
                MARK_MULADD_CHAIN_MUL | flag,
            );
        }
        let both = vec![
            Op::MulAdd { dst: 10, a: 1, b: 10, c: 10 },
            Op::Mul { dst: 11, a: 10, b: 4 },
        ];
        assert_marked(
            &both,
            1,
            Tag::MaxMin,
            0xFF00,
            MARK_MULADD_CHAIN_MUL | FLAG_MULADD_MUL_LEFT,
        );
        assert_marked(
            &[
                Op::MulAdd { dst: 10, a: 1, b: 2, c: 3 },
                Op::Mul { dst: 11, a: 4, b: 5 },
            ],
            2,
            Tag::MulAdd,
            0,
            0,
        );
    }

    #[test]
    #[rustfmt::skip]
    fn marked_mul_muladd_and_square_sqrt_match_wide() {
        for (second, flag) in [
            (Op::MulAdd { dst: 11, a: 10, b: 4, c: 5 }, FLAG_MULADD_MUL_LEFT),
            (Op::MulAdd { dst: 11, a: 4, b: 10, c: 5 }, 0),
        ] {
            let ops = vec![Op::Mul { dst: 10, a: 1, b: 2 }, second];
            assert_marked(&ops, 1, Tag::MaxMin, 0xF000, MARK_MUL_MULADD | flag);
        }
        let addend_alias = vec![
            Op::Mul { dst: 10, a: 1, b: 2 },
            Op::MulAdd { dst: 11, a: 10, b: 4, c: 10 },
        ];
        let fast = assert_marked(&addend_alias, 1, Tag::MulMulAdd, 0, 0);
        assert_eq!(fast[0].tag(), Tag::MulMulAdd);

        let square_sqrt = vec![
            Op::Mul { dst: 10, a: 1, b: 1 },
            Op::MulAdd { dst: 11, a: 10, b: 2, c: 3 },
            Op::Sqrt { dst: 12, src: 11 },
        ];
        assert_marked(
            &square_sqrt,
            1,
            Tag::MaxMin,
            0xF000,
            MARK_MULADD_SQRT3 | FLAG_MULADD_MUL_LEFT,
        );
        let square_sqrt_right = vec![
            Op::Mul { dst: 10, a: 1, b: 1 },
            Op::MulAdd { dst: 11, a: 2, b: 10, c: 10 },
            Op::Sqrt { dst: 12, src: 11 },
        ];
        assert_marked(
            &square_sqrt_right,
            1,
            Tag::MaxMin,
            0xF000,
            MARK_MULADD_SQRT3,
        );
        let non_square = vec![
            Op::Mul { dst: 10, a: 1, b: 2 },
            Op::MulAdd { dst: 11, a: 10, b: 3, c: 4 },
            Op::Sqrt { dst: 12, src: 11 },
        ];
        let fast = compiled_case(&non_square);
        assert_eq!(fast.len(), 2, "non-square keeps Sqrt separate: {fast:?}");
        assert_eq!(fast[0].tag(), Tag::MaxMin);
        assert_eq!(
            fast[0].imm() & 0xF000,
            MARK_MUL_MULADD | FLAG_MULADD_MUL_LEFT
        );
        assert_eq!(fast[1].tag(), Tag::Sqrt);
        check_parity(&fast, &non_square, initial_regs(), true);
    }

    #[test]
    #[rustfmt::skip]
    fn vec_bin_div_mix_chain_matches_wide_and_negative_controls() {
        let ops = vec![
            Op::VecBin { op: VecBinOp::Mul, count: 2, dst: 20, a: 14, b: 3 },
            Op::VecBinS { op: VecBinOp::Div, count: 2, dst: 14, a: 20, s: 8 },
            Op::VecBinS { op: VecBinOp::Mul, count: 2, dst: 16, a: 14, s: 9 },
            Op::VecBinS { op: VecBinOp::Add, count: 2, dst: 16, a: 16, s: 10 },
        ];
        let fast = compiled_case(&ops);
        assert_eq!(fast.len(), 3, "{fast:?}");
        assert_eq!(fast[0].tag(), Tag::VecBinSmoothU);
        assert_eq!(fast[0].imm(), MARK_DIV_MIX_CHAIN);
        assert_eq!(fast[1].tag(), Tag::VecBinS);
        assert_eq!(fast[2].tag(), Tag::VecBinSMulAddS);
        check_parity(&fast, &ops, initial_regs(), true);

        let count3 = vec![
            Op::VecBin { op: VecBinOp::Mul, count: 3, dst: 20, a: 14, b: 3 },
            Op::VecBinS { op: VecBinOp::Div, count: 3, dst: 14, a: 20, s: 8 },
            Op::VecBinS { op: VecBinOp::Mul, count: 3, dst: 17, a: 14, s: 9 },
            Op::VecBinS { op: VecBinOp::Add, count: 3, dst: 17, a: 17, s: 10 },
        ];
        let fast = compiled_case(&count3);
        assert_eq!(fast.len(), 3, "{fast:?}");
        assert_eq!(fast[0].tag(), Tag::VecBinSmoothU);
        assert_eq!(fast[0].imm(), MARK_DIV_MIX_CHAIN);
        check_parity(&fast, &count3, initial_regs(), true);

        let negative = vec![
            Op::VecBin { op: VecBinOp::Mul, count: 2, dst: 20, a: 14, b: 3 },
            Op::VecBinS { op: VecBinOp::Div, count: 2, dst: 14, a: 16, s: 8 },
            Op::VecBinS { op: VecBinOp::Mul, count: 2, dst: 18, a: 14, s: 9 },
            Op::VecBinS { op: VecBinOp::Add, count: 2, dst: 18, a: 18, s: 10 },
        ];
        let fast = compiled_case(&negative);
        assert!(
            fast.iter().all(|op| op.tag() != Tag::VecBinSmoothU),
            "mismatched div source stays split: {fast:?}"
        );
        check_parity(&fast, &negative, initial_regs(), true);
    }

    struct ShadowSumProbe;

    impl TextureSampler for ShadowSumProbe {
        fn sample_2d(&self, _sampler: u8, _u: Lane4, _v: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn sample_2d_lod(&self, _sampler: u8, _u: Lane4, _v: Lane4, _lod: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texel_fetch_2d(&self, _sampler: u8, _x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
            (2.0, 2.0)
        }

        fn sample_2d_shadow_16(
            &self,
            _slot: usize,
            u: &Lane16,
            v: &Lane16,
            ref_z: &Lane16,
            _active: &Lane16,
        ) -> Lane16 {
            u.add(*v).add(*ref_z)
        }
    }

    fn check_shadow_parity(ops: &[Op], fast: &[FastOp]) {
        let probe = ShadowSumProbe;
        let ctx = Ctx {
            uniforms: &[],
            samplers: &probe,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        for active in parity_masks() {
            let mut fast_regs = initial_regs();
            let mut wide_regs = initial_regs();
            let mut frag_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut frag_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs_fast = Outs {
                vert: None,
                frag: Some(&mut frag_fast),
            };
            let mut outs_wide = Outs {
                vert: None,
                frag: Some(&mut frag_wide),
            };
            let mut masks_fast = LaneMasks::new();
            let mut masks_wide = LaneMasks::new();
            let fast_mask = run(
                fast,
                ops,
                FastRegs(&mut fast_regs),
                &mut masks_fast,
                &ctx,
                &mut outs_fast,
                active,
            );
            let wide_mask = run_impl(
                SliceRegs(&mut wide_regs[..]),
                &mut masks_wide,
                &ctx,
                &mut outs_wide,
                ops,
                active,
            );
            assert_eq!(
                fast_mask.to_array().map(f32::to_bits),
                wide_mask.to_array().map(f32::to_bits)
            );
            assert_eq!(
                masks_fast.active.to_array().map(f32::to_bits),
                masks_wide.active.to_array().map(f32::to_bits)
            );
            for r in 0..FAST_REG_CAP {
                assert_eq!(
                    fast_regs[r].to_array().map(f32::to_bits),
                    wide_regs[r].to_array().map(f32::to_bits),
                    "register {r} differs"
                );
            }
        }
    }

    #[test]
    #[rustfmt::skip]
    fn fused_vec_clamp_sample2d_shadow_matches_wide() {
        let ops = vec![
            Op::VecClampS { dst: 20, src: 1, lo: 2, hi: 3, count: 2 },
            Op::Sample2DShadow { dst: 10, sampler: 0, u: 20, v: 21, ref_z: 4 },
        ];
        let fast = compiled_case(&ops);
        assert_eq!(fast.len(), 1);
        assert_eq!(fast[0].tag(), Tag::Sample2DShadow);
        assert_eq!(fast[0].e(), 0x80);
        assert_eq!(fast[0].imm(), 2 | (3 << 8));
        check_shadow_parity(&ops, &fast);

        let alias = vec![
            Op::VecClampS { dst: 20, src: 1, lo: 2, hi: 3, count: 2 },
            Op::Sample2DShadow { dst: 20, sampler: 0, u: 20, v: 21, ref_z: 20 },
        ];
        let fast = compiled_case(&alias);
        assert_eq!(fast.len(), 1);
        check_shadow_parity(&alias, &fast);

        let negative = vec![
            Op::VecClampS { dst: 20, src: 1, lo: 2, hi: 3, count: 2 },
            Op::Sample2DShadow { dst: 10, sampler: 0, u: 20, v: 22, ref_z: 4 },
        ];
        let fast = compiled_case(&negative);
        assert_eq!(fast.len(), 2);
        check_shadow_parity(&negative, &fast);

        let count3 = vec![
            Op::VecClampS { dst: 20, src: 1, lo: 2, hi: 3, count: 3 },
            Op::Sample2DShadow { dst: 10, sampler: 0, u: 20, v: 21, ref_z: 4 },
        ];
        let fast = compiled_case(&count3);
        assert_eq!(fast.len(), 2);
        check_shadow_parity(&count3, &fast);
    }
}

#[cfg(test)]
mod shadow_cache_tests {
    use super::*;
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{FastShadowUnit, TextureSampler, MAX_MRT_OUTPUTS};
    use crate::shader::vm::{Ctx, FastRegs, LaneMasks, Outs, FAST_REG_CAP};
    use core::cell::Cell;

    struct ShadowProbe {
        depth: [f32; 4],
        resolves: Cell<u32>,
    }

    impl TextureSampler for ShadowProbe {
        fn sample_2d(&self, _sampler: u8, _u: Lane4, _v: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn sample_2d_lod(&self, _sampler: u8, _u: Lane4, _v: Lane4, _lod: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texel_fetch_2d(&self, _sampler: u8, _x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }

        fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
            (2.0, 2.0)
        }

        fn fast_shadow_unit(&self, sampler: u8) -> Option<FastShadowUnit<'_>> {
            if sampler > 1 {
                return None;
            }
            self.resolves.set(self.resolves.get() + 1);
            Some(FastShadowUnit {
                depth: &self.depth,
                width: 2,
                height: 2,
                y_flipped: false,
                linear: false,
                func: 0x0203,
            })
        }
    }

    #[test]
    fn consecutive_shadow_taps_reuse_cached_unit_and_resolve_per_sampler() {
        let probe = ShadowProbe {
            depth: [0.25, 0.5, 0.75, 0.25],
            resolves: Cell::new(0),
        };
        let ctx = Ctx {
            uniforms: &[],
            samplers: &probe,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let op = |dst: u8, sampler: u8| FastOp::new(Tag::Sample2DShadow, dst, 1, 2, 3, sampler, 0);
        let fast_ops = [op(0, 0), op(0, 0), op(0, 0), op(4, 1), op(4, 1), op(8, 2)];
        let mut regs = [Lane16::zero(); FAST_REG_CAP];
        regs[1] = Lane16::splat_f32(0.5);
        regs[2] = Lane16::splat_f32(0.5);
        regs[3] = Lane16::splat_f32(0.5);
        let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut outs = Outs {
            vert: None,
            frag: Some(&mut frag),
        };
        let mut masks = LaneMasks::new();
        let _ = run(
            &fast_ops,
            &[],
            FastRegs(&mut regs),
            &mut masks,
            &ctx,
            &mut outs,
            Lane16::all_ones(),
        );
        // Sampler 0 and 1 each resolve once across their repeated taps; sampler 2 falls back.
        assert_eq!(probe.resolves.get(), 2);
        let zero = Lane16::zero().to_array().map(f32::to_bits);
        assert_eq!(regs[0].to_array().map(f32::to_bits), zero);
        assert_eq!(regs[4].to_array().map(f32::to_bits), zero);
        assert_eq!(
            regs[8].to_array().map(f32::to_bits),
            Lane16::splat_f32(1.0).to_array().map(f32::to_bits)
        );
    }
}
