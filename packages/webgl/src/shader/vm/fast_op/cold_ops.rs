// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    activate, exec_slow_op, exec_unary_transcendental, mask_from_nonzero, push_depth, st, st_set,
    Ctx, FastRegs, LaneMasks, Outs, RegFile, FAST_REG_CAP,
};
use super::chains::{
    exec_abs_fast, exec_deriv_fast, exec_dot3_max, exec_fract_fast, exec_masked_fast,
    exec_mul_chain3, exec_mul_mul_add_exit_vec_bin2, exec_norm3_fast, exec_sub_mul_add_chain,
    exec_sub_mul_masked_add_chain, exec_vec3_fast, exec_vec3_sub_norm3, exec_vec_bin_norm3,
    exec_vec_bin_smooth_u_chain,
};
use super::math_ops::{
    cmp_mask_byte, exec_arg_dot3_fast, exec_arg_dot3_quads_fast, exec_arg_dot3_vec_fmsub2_fast,
    exec_mul_add_unary_mul_fract_other_fast, exec_mul_add_unary_sin_exact_slow,
    exec_mul_add_unary_sin_fast, exec_mul_fract_fast, exec_reduce_dot3_fast,
    exec_scalar_sin_chain_exact_slow, exec_scalar_sin_chain_fast, exec_scalar_sin_chain_masked,
    exec_sin_mul_fract_active, exec_sin_mul_fract_alias_fast, exec_sin_mul_fract_exact_slow,
    exec_sin_mul_fract_masked_fast,
};
use super::sample_ops::{
    exec_load_reg_indexed, exec_load_uniform_indexed, exec_sample_2d_fast,
    exec_sample_2d_shadow_fast, exec_sample_escape_fast, exec_sampler_other_fast, exec_vec_store,
    exec_zero_fast, sample_cube_fast, sample_cube_lod_fast, texture_size_2d_fast,
};
use super::vec_ops::{
    exec_bitwise_fast, exec_cold_math_pair, exec_dot3_fast, exec_int_fast, exec_math_fast,
    exec_mul_add_mul_add_fast, exec_sqrt_mul_mul_add_fast, exec_sub_mul_add_cold,
    exec_transcendental_fast, exec_vec_bin_fast, exec_vec_bin_s_fast, exec_vec_bin_s_mul_add_fast,
    exec_vec_bin_s_mul_mul_fast, exec_vec_bin_s_mul_sub_fast, exec_vec_fmadd_fast,
    exec_vec_fmadd_floor_fract_fast, exec_vec_fmsub_s_cold, exec_vec_masked_fmadd_s_fast,
    exec_vec_select_cold, exec_vec_clamp_s_cold, exec_vec_un_fast,
};
use super::{FastOp, Tag};
use crate::math::Lane16;
use crate::shader::ir::Op;

/// Rare mask-stack control ops behind one outlined dispatcher. Returns target, `sp`, `all_active`
/// and a back-jump flag packed into one `u64`; `u32::MAX` means the block did not branch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_rare_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
    fast_ops: &[FastOp],
    pc: usize,
) -> u64 {
    if op.tag() == Tag::SubMulMaskedAddChain {
        let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
        let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
        return exec_sub_mul_masked_add_chain(regs, masks, op, op2, op3, sp, all_alive);
    }
    let mut regs = FastRegs(regs);
    let mut sp = sp;
    let mut all_active = all_active;
    let mut back = 0u64;
    let target = match op.tag() {
        Tag::MaskElseAdd => {
            let mut target = None;
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    target = Some(u32::from(op.imm()));
                }
            }
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let old = regs.rd(op.ra());
                regs.wr(
                    op.ra(),
                    if all_active {
                        v
                    } else {
                        Lane16::select(masks.active, v, old)
                    },
                );
            }
            target
        }
        Tag::MaskElseAddPop => {
            let mut target = None;
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    target = Some(u32::from(op.imm()));
                }
            }
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let old = regs.rd(op.ra());
                regs.wr(
                    op.ra(),
                    if all_active {
                        v
                    } else {
                        Lane16::select(masks.active, v, old)
                    },
                );
            }
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
                all_active = masks.active.mask_all();
            }
            target
        }
        Tag::MaskPopMaskedAdd => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
                all_active = masks.active.mask_all();
            }
            let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, old)
                },
            );
            None
        }
        Tag::MaskPopIfCmp => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
            }
            let next =
                st(&masks.stack, sp).and(cmp_mask_byte(op.c(), regs.rd(op.ra()), regs.rd(op.rb())));
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                None
            }
        }
        Tag::MaskPushMov | Tag::MaskPushMov2 => {
            let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                let v1 = regs.rd(op.rc());
                let old1 = regs.rd(op.rb());
                let o1 = if all_active {
                    v1
                } else {
                    Lane16::select(masks.active, v1, old1)
                };
                regs.wr(op.rb(), o1);
                if op.tag() == Tag::MaskPushMov2 {
                    let v2 = regs.rd(op.re());
                    let old2 = regs.rd(op.rd());
                    let o2 = if all_active {
                        v2
                    } else {
                        Lane16::select(masks.active, v2, old2)
                    };
                    regs.wr(op.rd(), o2);
                }
                None
            }
        }
        Tag::MaskedAddMaskPopMaskedAddLoopEnd => {
            let inc = regs.rd(op.rc());
            let first = regs.rd(op.ra());
            let v1 = first.add(inc);
            let out1 = if all_active {
                v1
            } else {
                Lane16::select(masks.active, v1, first)
            };
            regs.wr(op.ra(), out1);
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
            let second = regs.rd(op.rb());
            let v2 = second.add(inc);
            let out2 = if all1 {
                v2
            } else {
                Lane16::select(active1, v2, second)
            };
            regs.wr(op.rb(), out2);
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            } else if popped {
                masks.active = active1;
                all_active = all1;
            }
            back = 1;
            Some(u32::from(op.imm()))
        }
        Tag::EndIfExit | Tag::EndIfExitMul => {
            let still = regs.rd(op.ra()).andnot(masks.active);
            regs.wr(op.ra(), still);
            let parent = st(&masks.stack, sp.saturating_sub(1));
            let next = parent.and(mask_from_nonzero(still));
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                if op.tag() == Tag::EndIfExitMul {
                    let v = regs.rd(op.rc()).mul(regs.rd(op.rd()));
                    regs.wr(op.rb(), v);
                }
                None
            }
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
                Some(u32::from(op.imm()))
            } else {
                None
            }
        }
        // Second call sites for the outlined handlers `run` calls directly, keeping wasm-opt
        // from inlining them back into `run`.
        Tag::Dot3 => {
            exec_dot3_fast(&mut *regs.0, op);
            None
        }
        Tag::SqrtMulMulAdd => {
            exec_sqrt_mul_mul_add_fast(&mut *regs.0, op);
            None
        }
        Tag::MulMulAddExitVecBin2 => {
            let _ = exec_mul_mul_add_exit_vec_bin2(&mut *regs.0, masks, op, 0, true);
            None
        }
        Tag::Abs => {
            exec_abs_fast(&mut *regs.0, op);
            None
        }
        Tag::Fract => {
            exec_fract_fast(&mut *regs.0, op);
            None
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40) | (back << 41)
}

/// Cold op bodies behind one outlined dispatcher: its several call sites keep `wasm-opt -O3`'s
/// single-caller inliner from pulling rare handlers back into `run`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_cold_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    fast_ops: &[FastOp],
    slow_ops: &[Op],
    masks: &mut LaneMasks,
    all_active: bool,
    op: FastOp,
    pc: usize,
) {
    match op.tag() {
        Tag::Slow => {
            if let Some(&slow) = slow_ops.get(op.imm() as usize) {
                exec_slow_op(
                    &mut regs[..],
                    ctx,
                    outs,
                    &masks.active,
                    all_active,
                    ctx.fragment,
                    slow,
                );
            }
        }
        // Kept as a second call site for the outlined handlers `run` also calls directly, so
        // `wasm-opt -O3`'s single-caller inliner leaves them out of `run`.
        Tag::Sample => {
            exec_sample_escape_fast(regs, ctx, &masks.active, slow_ops, op.imm() as usize)
        }
        Tag::Sample2DLod | Tag::TexelFetch2D => {
            exec_sampler_other_fast(regs, ctx, &masks.active, all_active, op);
        }
        Tag::SampleCubeLod => {
            sample_cube_lod_fast(regs, ctx, &masks.active, op.a(), op.b(), op.c(), op.d());
        }
        Tag::SampleCube => {
            sample_cube_fast(
                regs,
                ctx,
                &masks.active,
                all_active,
                op.a(),
                op.b(),
                op.c(),
                op.d(),
                op.e(),
            );
        }
        Tag::TextureSize2D => {
            texture_size_2d_fast(regs, ctx, op.a(), op.b(), op.c());
        }
        Tag::BitBin => exec_bitwise_fast(regs, op),
        Tag::IntBin | Tag::IntUn => exec_int_fast(regs, op),
        Tag::RareMath | Tag::Mod | Tag::FloorMod | Tag::Trunc => {
            exec_math_fast(regs, ctx, slow_ops, op)
        }
        Tag::LoadUniformIndexed => {
            exec_load_uniform_indexed(regs, ctx.uniforms, op.a(), op.b(), op.imm(), op.c(), op.d())
        }
        Tag::LoadRegIndexed => {
            exec_load_reg_indexed(regs, op.a(), op.b(), op.imm(), op.c(), op.d())
        }
        Tag::ArgDot3 => exec_arg_dot3_fast(regs, &masks.active, all_active, op),
        Tag::ArgDot3VecFmsub2 => exec_arg_dot3_vec_fmsub2_fast(regs, &masks.active, all_active, op),
        Tag::ReduceDot3 => exec_reduce_dot3_fast(regs, &masks.active, all_active, op),
        Tag::MulAddUnaryMulFract => {
            let code = ((op.imm() >> 8) as u8) & 0x7F;
            if code == 0 {
                if (op.imm() >> 8) as u8 & 0x80 != 0 {
                    if all_active {
                        if op.imm() & 1 != 0 {
                            exec_sin_mul_fract_exact_slow(regs, op);
                        } else {
                            exec_sin_mul_fract_active(regs, op);
                        }
                    } else {
                        exec_sin_mul_fract_masked_fast(regs, &masks.active, op);
                    }
                } else {
                    exec_sin_mul_fract_alias_fast(regs, &masks.active, op);
                }
            } else {
                exec_mul_add_unary_mul_fract_other_fast(regs, &masks.active, op, code);
            }
        }
        Tag::MulAddUnary => {
            if (op.imm() >> 8) as u8 == 0 && op.imm() as u8 == op.a() {
                if all_active && op.imm() & 1 != 0 {
                    exec_mul_add_unary_sin_exact_slow(regs, op);
                } else {
                    exec_mul_add_unary_sin_fast(regs, &masks.active, all_active, op);
                }
            } else {
                let mut regs = FastRegs(regs);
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
        Tag::VecFmaddFloorFract => exec_vec_fmadd_floor_fract_fast(regs, op),
        Tag::BinaryMath => exec_transcendental_fast(regs, &masks.active, op, true),
        Tag::Rsqrt | Tag::Not | Tag::Select => {
            let mut regs = FastRegs(regs);
            let v = match op.tag() {
                Tag::Rsqrt => regs.rd(op.rb()).rsqrt(),
                Tag::Not => regs.rd(op.rb()).eq(Lane16::zero()),
                _ => Lane16::select(
                    mask_from_nonzero(regs.rd(op.rb())),
                    regs.rd(op.rc()),
                    regs.rd(op.rd()),
                ),
            };
            regs.wr(op.ra(), v);
        }
        Tag::VecFmadd => exec_vec_fmadd_fast(regs, &masks.active, op, all_active),
        Tag::VecMaskedFmaddS => exec_vec_masked_fmadd_s_fast(regs, &masks.active, op, all_active),
        Tag::VecFmsubS => exec_vec_fmsub_s_cold(regs, &masks.active, op, all_active),
        Tag::VecSelect => exec_vec_select_cold(regs, &masks.active, op, all_active),
        Tag::VecClampS => exec_vec_clamp_s_cold(regs, &masks.active, op, all_active),
        Tag::SubMulAdd => exec_sub_mul_add_cold(regs, op),
        Tag::MulAddMulAdd => exec_mul_add_mul_add_fast(regs, op),
        Tag::MulMax | Tag::SubMax | Tag::SubMin | Tag::DivLt | Tag::MaxMin => {
            exec_cold_math_pair(regs, op);
        }
        Tag::ArgDot3VecFmsub => {
            exec_arg_dot3_quads_fast(regs, &masks.active, all_active, op.a(), op.b(), op.c());
            let mut regs = FastRegs(regs);
            let s = regs.rd(u16::from(op.imm() as u8));
            let c = u16::from((op.imm() >> 8) as u8);
            let d = op.rd();
            let a = op.re();
            let v0 = regs.rd(a).mul_sub(s, regs.rd(c));
            regs.wr(d, v0);
            let v1 = regs.rd(a + 1).mul_sub(s, regs.rd(c + 1));
            regs.wr(d + 1, v1);
            let v2 = regs.rd(a + 2).mul_sub(s, regs.rd(c + 2));
            regs.wr(d + 2, v2);
        }
        // Second call sites for the fused handlers `run` also calls directly, so `wasm-opt -O3`
        // leaves them out of `run` instead of growing its frame and register pressure.
        Tag::Sample2DShadow => exec_sample_2d_shadow_fast(regs, ctx, &masks.active, all_active, op),
        Tag::VecBinSMulAddS => exec_vec_bin_s_mul_add_fast(regs, op),
        Tag::Vec3SubNorm3 => exec_vec3_sub_norm3(regs, op),
        Tag::VecBinNorm3 => exec_vec_bin_norm3(regs, op),
        Tag::Dot3Max => exec_dot3_max(regs, op),
        // Dead from `run`'s dispatch (it handles these tags directly); the extra call site
        // keeps wasm-opt -O3's single-caller inliner from pulling `exec_rare_fast` into `run`.
        Tag::MaskElseAdd
        | Tag::MaskElseAddPop
        | Tag::ExitIfCmp
        | Tag::MaskPopMaskedAdd
        | Tag::MaskPopIfCmp
        | Tag::EndIfExit
        | Tag::EndIfExitMul
        | Tag::MaskedAddMaskPopMaskedAddLoopEnd
        | Tag::MaskPushMov
        | Tag::MaskPushMov2 => {
            let _ = exec_rare_fast(regs, masks, op, 0, true, all_active, fast_ops, pc);
        }
        Tag::SubMulAddChain | Tag::VecBinSmoothU | Tag::MulChain3 => {
            let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
            let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
            match op.tag() {
                Tag::SubMulAddChain => exec_sub_mul_add_chain(regs, op, op2, op3),
                Tag::VecBinSmoothU => exec_vec_bin_smooth_u_chain(regs, op, op2, op3),
                _ => exec_mul_chain3(regs, op, op2, op3),
            }
        }
        Tag::ScalarSinChain => {
            let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
            if all_active {
                if op.imm() & 1 != 0 {
                    exec_scalar_sin_chain_exact_slow(regs, op, op2);
                } else {
                    exec_scalar_sin_chain_fast(regs, op, op2);
                }
            } else {
                exec_scalar_sin_chain_masked(regs, &masks.active, op, op2);
            }
        }
        // Second call sites for the remaining outlined handlers `run` calls directly.
        Tag::Sample2D => {
            exec_sample_2d_fast(
                regs,
                ctx,
                &masks.active,
                all_active,
                op.a(),
                op.b(),
                op.c(),
                op.d(),
            );
        }
        Tag::VecStoreOutput => {
            exec_vec_store(&*regs, ctx, outs, &masks.active, all_active, op);
        }
        Tag::LoadBuiltin => match ctx.builtins.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        Tag::LoadInput => match ctx.inputs.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        Tag::MulFract => exec_mul_fract_fast(regs, op),
        Tag::VecBin => exec_vec_bin_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::VecBinS => exec_vec_bin_s_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::VecBinSMulSub => exec_vec_bin_s_mul_sub_fast(regs, op),
        Tag::VecBinSMulMul => exec_vec_bin_s_mul_mul_fast(regs, op),
        Tag::VecUn => exec_vec_un_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::MaskedMov
        | Tag::MaskedMov2
        | Tag::MaskedSub
        | Tag::MaskedMul
        | Tag::MaskedMulAdd
        | Tag::MaskedClearIf
        | Tag::Step => exec_masked_fast(regs, &masks.active, all_active, op),
        Tag::Deriv => exec_deriv_fast(regs, op, ctx.deriv_scale.to_bits()),
        Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => exec_vec3_fast(regs, op),
        Tag::Norm3 => exec_norm3_fast(regs, op),
        _ => {}
    }
}
