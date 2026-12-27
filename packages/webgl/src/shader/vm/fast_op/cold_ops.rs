// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    activate, exec_slow_op, mask_from_nonzero, push_depth, st, st_set, Ctx, FastRegs, LaneMasks,
    Outs, RegFile, FAST_REG_CAP,
};
use super::chains::{
    exec_abs_fast, exec_fract_fast, exec_mul_mul_add_exit_vec_bin2, exec_sub_mul_masked_add_chain,
};
use super::math_ops::{
    cmp_mask_byte, exec_arg_dot3_quads_fast, exec_mul_add_unary_mul_fract_other_fast,
    exec_sin_mul_fract_active, exec_sin_mul_fract_alias_fast, exec_sin_mul_fract_exact_slow,
    exec_sin_mul_fract_masked_fast,
};
use super::sample_ops::exec_zero_fast;
use super::vec_ops::{exec_dot3_fast, exec_sqrt_mul_mul_add_fast, exec_vec_fmadd_floor_fract_fast};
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
pub(super) fn exec_cold_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    slow_ops: &[Op],
    masks: &mut LaneMasks,
    all_active: bool,
    op: FastOp,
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
        Tag::VecFmaddFloorFract => exec_vec_fmadd_floor_fract_fast(regs, op),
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
        Tag::MulMax | Tag::SubMax | Tag::SubMin | Tag::DivLt | Tag::MaxMin => {
            let mut regs = FastRegs(regs);
            match op.tag() {
                Tag::MulMax => {
                    let t = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                    regs.wr(op.ra(), t);
                    let lo = u16::from(op.imm() as u8);
                    let v = regs.rd(op.re()).max(regs.rd(lo));
                    regs.wr(op.rd(), v);
                }
                Tag::SubMax | Tag::SubMin => {
                    let t = regs.rd(op.rb()).sub(regs.rd(op.rc()));
                    regs.wr(op.ra(), t);
                    let other = regs.rd(op.re());
                    let v = match (op.tag() == Tag::SubMin, op.imm() & 1 == 0) {
                        (false, true) => t.max(other),
                        (false, false) => other.max(t),
                        (true, true) => t.min(other),
                        (true, false) => other.min(t),
                    };
                    regs.wr(op.rd(), v);
                }
                _ => {
                    let lo = u16::from(op.imm() as u8);
                    let t = if op.tag() == Tag::MaxMin {
                        regs.rd(op.rb()).max(regs.rd(op.rc()))
                    } else {
                        regs.rd(op.rb()).div(regs.rd(op.rc()))
                    };
                    regs.wr(op.ra(), t);
                    let v = if op.tag() == Tag::MaxMin {
                        regs.rd(op.re()).min(regs.rd(lo))
                    } else {
                        regs.rd(op.re()).lt(regs.rd(lo))
                    };
                    regs.wr(op.rd(), v);
                }
            }
        }
        Tag::LoadBuiltin => match ctx.builtins.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        Tag::LoadInput => match ctx.inputs.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        _ => {}
    }
}
