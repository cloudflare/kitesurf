// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::Lane16;
use crate::shader::ir::Op;

use super::control::{discard_slow, exec_loop_ctl, exec_return_slow, exec_slow_op};
use super::fast_op::{self, FastOp};
use super::sample::{exec_sample_lod_fast, exec_texel_fetch_fast};
use super::util::st_set;
use super::{Ctx, FastRegs, LaneMasks, Outs, RegFile, SliceRegs, FAST_REG_CAP, MAX_BACK_JUMPS};

/// Dispatches to the fixed-capacity fast path when the verified register count fits it.
/// `ops` empty means the shader's own lowered stream is self-contained, so no wide op is needed.
/// Inlined into every stage entry point, so `fast_op::run` keeps several call sites and
/// `wasm-opt -O3` cannot fold the whole interpreter into a single caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    regs: &mut [Lane16],
    num_regs: usize,
    masks: &mut LaneMasks,
    fast_ops: Option<&[FastOp]>,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    if num_regs <= FAST_REG_CAP {
        if let Some(fast) = fast_ops {
            if ops.is_empty() || fast.len() == ops.len() {
                if let Some(prefix) = regs.get_mut(..FAST_REG_CAP) {
                    if let Ok(fixed) = <&mut [Lane16; FAST_REG_CAP]>::try_from(prefix) {
                        return fast_op::run(
                            fast,
                            ops,
                            FastRegs(fixed),
                            masks,
                            ctx,
                            outs,
                            active_in,
                        );
                    }
                }
            }
        }
    }
    let len = num_regs.min(regs.len());
    run_slow(
        SliceRegs(&mut regs[..len]),
        masks,
        ctx,
        outs,
        ops,
        active_in,
    )
}

/// Cold fallback for the rare shader that needs more than `FAST_REG_CAP` registers.
#[cold]
#[inline(never)]
pub(super) fn run_slow(
    regs: SliceRegs<'_>,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    run_impl(regs, masks, ctx, outs, ops, active_in)
}

#[inline(always)]
#[allow(clippy::too_many_lines)]
pub(super) fn run_impl<R: RegFile>(
    mut regs: R,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    let fragment = ctx.fragment;
    let mut sp = 0usize;
    st_set(&mut masks.stack, 0, active_in);
    masks.active = active_in;
    masks.retired = Lane16::zero();
    masks.discarded = Lane16::zero();
    let mut all_alive = true;
    let mut all_active = active_in.mask_all();
    let mut pc = 0usize;
    let mut back_jumps = 0u32;

    while let Some(op) = ops.get(pc) {
        match *op {
            // The two 16-wide lookups share the packed interpreter's outlined bodies. The extra
            // call site is what keeps `wasm-opt -O3` from folding them into `fast_op::run`.
            Op::Sample2DLod {
                dst,
                sampler,
                u,
                v,
                lod,
            } => {
                exec_sample_lod_fast(
                    regs.as_mut_slice(),
                    ctx,
                    &masks.active,
                    all_active,
                    dst,
                    u,
                    v,
                    sampler,
                    lod,
                );
            }
            Op::TexelFetch2D {
                dst,
                sampler,
                x,
                y,
                lod,
            } => {
                exec_texel_fetch_fast(
                    regs.as_mut_slice(),
                    ctx,
                    &masks.active,
                    all_active,
                    dst,
                    x,
                    y,
                    sampler,
                    lod,
                );
            }
            // The marker only speeds up the packed interpreter; the wide path runs the span's ops
            // in order on the next iterations, which is exactly what the span computes.
            Op::UniformSpan { .. } => {}
            Op::Jump { target } => {
                back_jumps += 1;
                if back_jumps >= MAX_BACK_JUMPS {
                    break;
                }
                pc = target as usize;
                continue;
            }
            Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::MaskElse { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskPop
            | Op::EndIfExit { .. } => {
                let packed =
                    exec_loop_ctl(regs.as_mut_slice(), op, masks, sp, all_alive, all_active);
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                let target = packed as u32;
                if target != u32::MAX {
                    if matches!(op, Op::LoopEnd { .. }) {
                        back_jumps += 1;
                        if back_jumps >= MAX_BACK_JUMPS {
                            break;
                        }
                    }
                    pc = target as usize;
                    continue;
                }
            }
            Op::ReturnVec4 { src } => {
                let state = exec_return_slow(
                    regs.as_mut_slice(),
                    masks,
                    outs,
                    src,
                    sp,
                    fragment,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Op::Discard => {
                let state = discard_slow(masks, sp);
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            // Every other op shares one out-of-line handler with the fast path, which keeps that
            // handler on two call sites so `wasm-opt -O3` cannot fold it into `fast_op::run`.
            _ => {
                exec_slow_op(
                    regs.as_mut_slice(),
                    ctx,
                    outs,
                    &masks.active,
                    all_active,
                    fragment,
                    *op,
                );
            }
        }
        pc += 1;
    }
    Lane16::all_ones().andnot(masks.discarded)
}
