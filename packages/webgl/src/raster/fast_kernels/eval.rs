// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::ops::*;
use super::*;

/// Evaluates a tape over all 16 lanes at once, loading each operand only in the arm that
/// reads it so at most two Lane16 values stay live on x86-64.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_tape_ops<const N: usize, const FUSED: bool>(
    tape: &MicroTape,
    ops: &[MicroOp],
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
    mut discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let consts = &tape.consts;
    // Every temporary lane is written before it is read, so the shared file needs no zeroing.
    let mut run_ctx = RunCtx {
        deltas: UvDeltas::none(),
        inputs,
        consts,
        active,
        fast_unit: None,
    };
    if FUSED && tape.uv_delta_count != 0 {
        run_ctx.deltas.resolve_into(tape, uniforms);
    }
    let mut uv_i = 0usize;
    let mut op_pos = 0usize;
    let mut skip_ops = 0u32;
    for op in ops {
        if FUSED && skip_ops > 0 {
            skip_ops -= 1;
            op_pos += 1;
            continue;
        }
        let cur_pos = op_pos;
        if FUSED {
            op_pos += 1;
        }
        let kind = op.kind() & 0x1f;
        if FUSED && kind.wrapping_sub(K_SAMPLE2D_MULS) < 2 {
            // A fused sample op resolves its unit once per run of taps that share it, so a
            // 9-tap blur reuses one level, filter and wrap resolution instead of per tap.
            let sampler = fused_sampler(op);
            if run_ctx.fast_unit.as_ref().map(|(cached, _)| *cached) != Some(sampler) {
                run_ctx.fast_unit = Some((sampler, samplers.fast_2d_unit(sampler)));
            }
            let unit = run_ctx
                .fast_unit
                .as_ref()
                .and_then(|(_, unit)| unit.as_ref());
            if kind == K_SAMPLE2D_MADD {
                if op.kind() & 0x80 != 0 {
                    let regs = &mut *tape_regs;
                    let run_ok = unit.is_some()
                        && run_ctx.deltas.all_scalar
                        && op.a() >> 6 == SRC_INPUT
                        && op.b() >> 6 == SRC_INPUT
                        && op.c() >= (SRC_CONST << 6);
                    let used = if run_ok {
                        tape_sample2d_madd_uv_run(
                            regs,
                            ops.get(cur_pos..).unwrap_or(&[]),
                            tape.uv_ops.get(uv_i..).unwrap_or(&[]),
                            &run_ctx,
                        )
                    } else {
                        0
                    };
                    if used != 0 {
                        uv_i += used;
                        skip_ops = used as u32 - 1;
                        continue;
                    }
                    let packed = tape.uv_ops.get(uv_i).copied().unwrap_or(0);
                    uv_i += 1;
                    tape_sample2d_madd_uv(
                        regs,
                        op,
                        packed,
                        inputs,
                        uniforms,
                        samplers,
                        active,
                        tape,
                        &run_ctx.deltas,
                        unit,
                    );
                } else {
                    let regs = &mut *tape_regs;
                    tape_sample2d_madd(regs, op, inputs, uniforms, consts, samplers, active, unit);
                }
            } else if op.kind() & 0x80 != 0 {
                let regs = &mut *tape_regs;
                let packed = tape.uv_ops.get(uv_i).copied().unwrap_or(0);
                uv_i += 1;
                tape_sample2d_muls_uv(
                    regs,
                    op,
                    packed,
                    inputs,
                    uniforms,
                    samplers,
                    active,
                    tape,
                    &run_ctx.deltas,
                    unit,
                );
            } else {
                let regs = &mut *tape_regs;
                tape_sample2d_muls(regs, op, inputs, uniforms, consts, samplers, active, unit);
            }
            continue;
        }
        let regs = &mut *tape_regs;
        match kind {
            K_SAMPLE2D => {
                tape_sample2d(regs, op, inputs, uniforms, consts, samplers, active);
            }
            K_DISCARD_IF => {
                if let Some(m) = discard_mask.as_deref_mut() {
                    tape_discard_if(&*regs, op, inputs, uniforms, consts, active, m);
                }
            }
            K_DISCARD_CMP => {
                if let Some(m) = discard_mask.as_deref_mut() {
                    tape_discard_cmp(&*regs, op, inputs, uniforms, consts, active, m);
                }
            }
            K_LOAD => {
                if !tape_load(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VMULS => {
                if op.kind() & 0x80 != 0 {
                    if !tape_vmul_chain(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vmuls(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VADD | K_VSUB | K_VMUL => {
                if op.kind() & 0x80 != 0 {
                    if !tape_vmul_chain(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vbin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_SUB | K_ADD | K_MUL | K_DIV | K_MAX | K_MIN => {
                if op.kind() & 0x80 != 0 {
                    let ok = if op.kind() & 0x1f == K_MIN {
                        tape_vec_clamp_s(regs, op, inputs, uniforms, consts)
                    } else {
                        tape_smoothstep(regs, op, inputs, uniforms, consts)
                    };
                    if !ok {
                        return false;
                    }
                } else if op.kind() & 0x60 == 0 {
                    if !tape_scalar_bin(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vbin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_CLAMP => {
                if op.kind() & 0x80 != 0 {
                    if !tape_sub_div_clamp(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_clamp(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VFMADDS => {
                if !tape_vfmadds(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_MULADD => {
                if op.kind() & 0x80 != 0 {
                    tape_sin_madd(regs, op, inputs, uniforms, consts);
                } else if !tape_vfmadds(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_SELECT => tape_select(regs, op, inputs, uniforms, consts),
            K_POW => {
                if op.kind() & 0x80 != 0 {
                    tape_vec_mix_s(regs, op, inputs, uniforms, consts);
                } else {
                    tape_pow(regs, op, inputs, uniforms, consts);
                }
            }
            K_SQRT | K_RSQRT => tape_sqrt(regs, op, inputs, uniforms, consts),
            K_DOT3 => {
                if !tape_dot3(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_DOT3_MAX => {
                if op.kind() & 0x80 != 0 {
                    match op.c() {
                        EXT_FRAG_X | EXT_FRAG_Y => {
                            let Some(aux) = aux else { return false };
                            let dst = op.dst() as usize & (N - 1);
                            let src = if op.c() == EXT_FRAG_X {
                                aux.frag_x
                            } else {
                                aux.frag_y
                            };
                            // Reverse order keeps four v128 loads/stores; forward copies
                            // lower to eight 64-bit moves in LLVM's 64-byte memcpy.
                            for q in (0..4).rev() {
                                regs[dst].0[q] = src[q];
                            }
                        }
                        EXT_DFDX | EXT_DFDY | EXT_FWIDTH => {
                            if !tape_deriv(regs, op, inputs, uniforms, consts, aux) {
                                return false;
                            }
                        }
                        EXT_SIN => tape_sin(regs, op, inputs, uniforms, consts),
                        EXT_COS | EXT_ABS => tape_cos_abs(regs, op, inputs, uniforms, consts),
                        EXT_MUL_SIN => tape_sin_mul(regs, op, inputs, uniforms, consts),
                        EXT_MUL_COS => tape_cos_mul(regs, op, inputs, uniforms, consts),
                        EXT_VADDS | EXT_VSUBS | EXT_VSUBR => {
                            if !tape_vbin_s(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_FLOOR..=EXT_LOG2).contains(&code) => {
                            if !tape_scalar_unary(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_VNEG..=EXT_VCOS).contains(&code) => {
                            if !tape_vec_unary(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_VMAXS..=EXT_VDIVR).contains(&code) => {
                            if !tape_vec_bin_s_extra(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                } else if !tape_dot3_max(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_NORM3 => {
                if !tape_norm3(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_NORM3_BIN => {
                if !tape_norm3_bin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            _ => {
                if !tape_cold_op(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
        }
    }
    let Some(out) = outs.first_mut() else {
        return false;
    };
    tape_out(tape, tape_regs, inputs, uniforms, out);
    true
}

/// Copies one temporary tape output lane into `out`; inlined so the four output channels
/// avoid an outlined call per batch.
#[inline(always)]
fn tape_out_temp(regs: &TapeRegs, src: u8, out: &mut Lane16) {
    *out = regs[usize::from(src) & (MAX_TEMPS - 1)];
}

/// Resolves one scalar or varying tape output lane into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_out_scalar(
    src: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    out: &mut Lane16,
) {
    let slot = (src & 63) as usize;
    *out = match src >> 6 {
        SRC_INPUT => inputs
            .get(slot)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src)))),
        SRC_UNIFORM => Lane16::splat_f32(
            uniforms
                .get(slot)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        ),
        _ => Lane16::splat_f32(consts[usize::from(src) & (MAX_TAPE_CONSTS - 1)]),
    };
}

/// Resolves the four tape output lanes into `out`; shared by every `eval_tape_ops` copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_out(
    tape: &MicroTape,
    regs: &TapeRegs,
    inputs: &[Lane16],
    uniforms: &[f32],
    out: &mut [Lane16; 4],
) {
    let consts = &tape.consts;
    let out_src = u32::from_le_bytes(tape.out);
    for (ch, slot) in out.iter_mut().enumerate() {
        let src = (out_src >> (ch * 8)) as u8;
        if src < 64 {
            tape_out_temp(regs, src, slot);
        } else {
            tape_out_scalar(src, inputs, uniforms, consts, slot);
        }
    }
}

/// Evaluates a tape with a by-value active mask, keeping callers off an address-taken copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_tape_owned(
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    eval_tape(
        tape,
        inputs,
        uniforms,
        samplers,
        &active,
        outs,
        discard_mask,
        tape_regs,
        aux,
    )
}

/// Evaluates a tape for one 16-lane batch into `outs[0]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn eval_tape(
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
    mut discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    if usize::from(tape.inputs) > inputs.len() || usize::from(tape.uniforms) > uniforms.len() {
        return false;
    }
    let ops = tape.ops.get(..tape.len as usize).unwrap_or(&tape.ops);
    let need = usize::from(tape.num_temps) + if tape.needs_scratch() { 4 } else { 0 };
    if need <= 16 {
        let mask = discard_mask.as_deref_mut();
        if tape.has_fused() {
            eval_tape_ops::<16, true>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<16, false>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        }
    } else {
        let mask = discard_mask.as_deref_mut();
        if tape.has_fused() {
            eval_tape_ops::<32, true>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<32, false>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        }
    }
}
