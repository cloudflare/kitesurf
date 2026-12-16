// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    activate, exec_discard, exec_divergent_return, exec_sincos, exec_texel_fetch_fast,
    exec_unary_transcendental, mask_from_nonzero, merge_frag_return, push_depth, st, st_set, Ctx,
    FastRegs, LaneMasks, Outs, RegFile, FAST_REG_CAP,
};
use super::chains::{
    exec_abs_fast, exec_deriv_fast, exec_dot3_max, exec_fract_fast, exec_masked_fast,
    exec_mul_chain3, exec_mul_mul_add_exit_vec_bin2, exec_norm3_fast, exec_sub_mul_add_chain,
    exec_sub_mul_masked_add_chain, exec_vec3_fast, exec_vec3_sub_norm3, exec_vec_bin_norm3,
    exec_vec_bin_smooth_u_chain,
};
use super::cold_ops::{exec_cold_fast, exec_rare_fast};
use super::math_ops::{
    cmp_mask_byte, exec_mul_add_unary_sin_fast, exec_mul_fract_fast, exec_scalar_sin_chain_fast,
    exec_scalar_sin_chain_masked, exec_sin_mul_fract_active,
};
use super::sample_ops::{
    exec_load_input_store_fast, exec_load_uniform_indexed, exec_sample_2d_fast,
    exec_sample_2d_shadow_fast, exec_sample_escape_fast, exec_sampler_other_fast, exec_vec_load,
    exec_vec_load_return_fast, exec_vec_store, exec_zero_fast,
};
use super::span_ops::exec_uniform_span;
use super::vec_ops::{
    exec_bitwise_fast, exec_cold_math_pair, exec_dot3_fast, exec_math_fast,
    exec_mul_add_mul_add_fast, exec_sqrt_mul_mul_add_fast, exec_transcendental_fast,
    exec_vec_bin_fast, exec_vec_bin_s_fast, exec_vec_bin_s_mul_add_fast,
    exec_vec_bin_s_mul_mul_fast, exec_vec_bin_s_mul_sub_fast, exec_vec_fmadd_fast,
    exec_vec_fmadd_floor_fract_interleaved, exec_vec_masked_fmadd_s_fast, exec_vec_op_fast,
    exec_vec_un_fast,
};
use super::{FastOp, Tag};
use crate::math::Lane16;
use crate::shader::ir::Op;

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

/// `LoopPush`, `MaskElse` and `ExitIf`: the rare block entry/else/exit ops, which share the wide
/// interpreter's `exec_loop_ctl`. Returns target, sp and all_active packed in one `u64` so `run`
/// needs no address-taken flow locals; `u32::MAX` means the block did not branch.
#[inline(never)]
fn exec_loop_ctl_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut regs = FastRegs(regs);
    let mut sp = sp;
    let mut all_active = all_active;
    // Inlined `LoopPush`/`MaskElse`/`ExitIf` bodies: constructing an `Op` for the shared
    // `exec_loop_ctl` would need a 48-byte shadow frame.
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
        Tag::LoopPush => {
            let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(u32::from(op.imm()))
            } else {
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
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
            Tag::LoadRegIndexed
            | Tag::ArgDot3
            | Tag::ArgDot3VecFmsub
            | Tag::ArgDot3VecFmsub2
            | Tag::ReduceDot3
            | Tag::Rsqrt
            | Tag::Not
            | Tag::Select
            | Tag::VecFmsubS
            | Tag::VecSelect
            | Tag::VecClampS
            | Tag::SubMulAdd => {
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
                exec_sample_2d_shadow_fast(&mut *regs.0, ctx, &masks.active, all_active, op);
            }
            Tag::Sample2DLod | Tag::SampleCubeLod | Tag::TextureSize2D => {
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
                exec_sincos(&mut regs, op.ra(), op.rb(), op.rc(), &masks.active);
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
            Tag::LoadBuiltin => match ctx.builtins.get(op.imm() as usize) {
                Some(v) => *regs.slot_mut(op.a()) = *v,
                None => exec_zero_fast(&mut *regs.0, op.a()),
            },
            Tag::LoadInput => match ctx.inputs.get(op.imm() as usize) {
                Some(v) => *regs.slot_mut(op.a()) = *v,
                None => exec_zero_fast(&mut *regs.0, op.a()),
            },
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
            Tag::StoreOutput => {
                let value = *regs.slot(op.a());
                let slot = usize::from(op.imm());
                if fragment {
                    if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
                        if all_active {
                            out[slot % 4] = value;
                        } else {
                            let old = out[slot % 4];
                            out[slot % 4] = Lane16::select(masks.active, value, old);
                        }
                    }
                } else if let Some(out) = outs.vert.as_mut().and_then(|out| out.get_mut(slot)) {
                    *out = value;
                }
            }
            Tag::Mov => {
                let v = *regs.slot(op.b());
                *regs.slot_mut(op.a()) = v;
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
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                regs.wr(op.ra(), b.mul(c));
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
                unroll4!(
                    op.rd(),
                    |i| {
                        let v = regs.rd(op.rb() + i);
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
            }
            Tag::VecMaskedMov => {
                if all_active {
                    unroll4!(
                        op.rd(),
                        |i| {
                            let v = regs.rd(op.rb() + i);
                            regs.wr(op.ra() + i, v);
                        },
                        {
                            exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                        }
                    );
                } else {
                    let active = masks.active;
                    unroll4!(
                        op.rd(),
                        |i| {
                            let v = regs.rd(op.rb() + i);
                            let old = regs.rd(op.ra() + i);
                            regs.wr(op.ra() + i, Lane16::select(active, v, old));
                        },
                        {
                            exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                        }
                    );
                }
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
                let s = regs.rd(op.rc());
                unroll4!(
                    op.re(),
                    |i| {
                        let v = regs.rd(op.rb() + i).mul_add(s, regs.rd(op.rd() + i));
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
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
            Tag::VecMixS => {
                let t = regs.rd(op.rd());
                unroll4!(
                    op.re(),
                    |i| {
                        let a = regs.rd(op.rb() + i);
                        let v = regs.rd(op.rc() + i).sub(a).mul_add(t, a);
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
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
            Tag::GtGt => {
                let v = regs.rd(op.rb()).gt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
                let b2 = u16::from(op.imm() as u8);
                let v2 = regs.rd(op.re()).gt(regs.rd(b2));
                regs.wr(op.rd(), v2);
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
            Tag::And => {
                let v = regs.rd(op.rb()).and(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Or => {
                let v = regs.rd(op.rb()).or(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::OrMaskedClearIf => {
                let v = regs.rd(op.rb()).or(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
                let mask = masks.active.and(mask_from_nonzero(regs.rd(op.re())));
                let old = regs.rd(op.rd());
                regs.wr(op.rd(), old.andnot(mask));
            }
            Tag::MaskedAdd => {
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let v = b.add(c);
                let out = if all_active {
                    v
                } else {
                    let old = if op.ra() == op.rb() {
                        b
                    } else if op.ra() == op.rc() {
                        c
                    } else {
                        regs.rd(op.ra())
                    };
                    Lane16::select(masks.active, v, old)
                };
                regs.wr(op.ra(), out);
            }
            Tag::MaskedMov
            | Tag::MaskedMov2
            | Tag::MaskedSub
            | Tag::MaskedMul
            | Tag::MaskedMulAdd
            | Tag::MaskedClearIf
            | Tag::Step => {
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
                loop_ctl!(op);
            }
            Tag::LoopLt => {
                let next = st(&masks.stack, sp).and(regs.rd(op.ra()).lt(regs.rd(op.rb())));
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
                let next = st(&masks.stack, sp).and(cond);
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
            Tag::MaskPopMaskedAddLoopEnd => {
                let popped = sp > 0;
                let (active1, all1) = if popped {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active1 = activate(parent, masks.retired, all_alive);
                    let all1 = active1.mask_all();
                    (active1, all1)
                } else {
                    (masks.active, all_active)
                };
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let v = b.add(c);
                let out = if all1 {
                    v
                } else {
                    let old = if op.ra() == op.rb() {
                        b
                    } else if op.ra() == op.rc() {
                        c
                    } else {
                        regs.rd(op.ra())
                    };
                    Lane16::select(active1, v, old)
                };
                regs.wr(op.ra(), out);
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = activate(parent, masks.retired, all_alive);
                    all_active = active.mask_all();
                    masks.active = active;
                } else if popped {
                    masks.active = active1;
                    all_active = all1;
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
            Tag::MaskPush => {
                let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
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
            Tag::IfCmp | Tag::IfCmpMov => {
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
                if op.tag() == Tag::IfCmpMov {
                    let v = regs.rd(op.re());
                    let old = regs.rd(op.rd());
                    regs.wr(
                        op.rd(),
                        if all_active {
                            v
                        } else {
                            Lane16::select(active, v, old)
                        },
                    );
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
            Tag::MulAddUnary => {
                if (op.imm() >> 8) as u8 == 0 && op.imm() as u8 == op.a() {
                    exec_mul_add_unary_sin_fast(&mut *regs.0, &masks.active, all_active, op);
                } else {
                    let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
                    regs.wr(op.ra(), v);
                    exec_unary_transcendental(
                        &mut regs,
                        (op.imm() >> 8) as u8,
                        u16::from(op.e()),
                        u16::from(op.imm() as u8),
                        &masks.active,
                    );
                }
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
            Tag::AddMul => {
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let t = b.add(c);
                let bimm = u16::from(op.imm() as u8);
                if op.imm() & 0x8000 != 0 {
                    let r = if bimm == op.ra() { t } else { regs.rd(bimm) };
                    regs.wr(op.ra(), t);
                    regs.wr(op.rd(), t.mul(r));
                } else {
                    regs.wr(op.ra(), t);
                    let l = if op.re() == op.ra() {
                        t
                    } else if op.re() == op.rb() {
                        b
                    } else if op.re() == op.rc() {
                        c
                    } else {
                        regs.rd(op.re())
                    };
                    let r = if bimm == op.re() {
                        l
                    } else if bimm == op.ra() {
                        t
                    } else if bimm == op.rb() {
                        b
                    } else if bimm == op.rc() {
                        c
                    } else {
                        regs.rd(bimm)
                    };
                    regs.wr(op.rd(), l.mul(r));
                }
            }
            Tag::MulMaskedMulAdd => {
                let m = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), m);
                let lo = u16::from(op.imm() as u8);
                let hi = u16::from((op.imm() >> 8) as u8);
                let v = regs.rd(op.re()).mul_add(regs.rd(lo), regs.rd(hi));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.rd()))
                };
                regs.wr(op.rd(), out);
            }
            Tag::MaskedAddMaskedMulAdd => {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.ra()))
                };
                regs.wr(op.ra(), out);
                let lo = u16::from(op.imm() as u8);
                let hi = u16::from((op.imm() >> 8) as u8);
                let e = regs.rd(op.re());
                let l = regs.rd(lo);
                let h = regs.rd(hi);
                let v2 = e.mul_add(l, h);
                let out2 = if all_active {
                    v2
                } else {
                    let old2 = if op.rd() == lo {
                        l
                    } else if op.rd() == hi {
                        h
                    } else if op.rd() == op.re() {
                        e
                    } else {
                        regs.rd(op.rd())
                    };
                    Lane16::select(masks.active, v2, old2)
                };
                regs.wr(op.rd(), out2);
            }
            Tag::MulMulAdd => {
                let t = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), t);
                let b = u16::from(op.imm() as u8);
                let v = regs.rd(op.re()).mul_add(regs.rd(b), t);
                regs.wr(op.rd(), v);
            }
            Tag::Mul2 => {
                let v1 = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                let v2 = regs.rd(op.rd()).mul(regs.rd(op.re()));
                regs.wr(op.ra(), v1);
                regs.wr(u16::from(op.imm() as u8), v2);
            }
            Tag::SubDivClamp => {
                let b = regs.rd(op.rb());
                let c = regs.rd(op.rc());
                let t = b.sub(c);
                regs.wr(op.ra(), t);
                let q = t.div(regs.rd(op.re()));
                regs.wr(op.rd(), q);
                let lo = regs.rd(u16::from(op.imm() as u8));
                let hi = regs.rd(u16::from((op.imm() >> 8) as u8));
                let v = q.max(lo).min(hi);
                regs.wr(op.ra(), v);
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
