// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::ops::*;
use super::*;
use crate::texture::Fast2DUnit;

/// Evaluates scalar `Add`/`Sub`/`Mul` when both operands are temporaries, avoiding the
/// outlined helper's call, width check and kind dispatch for the common tape shape.
#[inline(always)]
fn scalar_bin_temps(regs: &mut TapeRegs, head: u32, kind: u8) -> bool {
    if !matches!(kind, K_ADD | K_SUB | K_MUL) {
        return false;
    }
    let a = (head >> 16) as u8;
    let b = (head >> 24) as u8;
    if a >= 64 || b >= 64 {
        return false;
    }
    let mask = MAX_TEMPS - 1;
    let av = regs[usize::from(a) & mask];
    let bv = regs[usize::from(b) & mask];
    let dst = usize::from((head >> 8) as u8) & mask;
    regs[dst] = match kind {
        K_ADD => av.add(bv),
        K_SUB => av.sub(bv),
        _ => av.mul(bv),
    };
    true
}

/// Resolves and returns the cached 2D unit for `sampler`; outlined so the dispatch loop
/// carries no cache branch or resolve locals on the single-tap path.
#[inline(never)]
fn cached_fast_unit<'a, 'b>(
    cache: &'a mut Option<(u8, Option<Fast2DUnit<'b>>)>,
    samplers: &'b dyn TextureSampler,
    sampler: u8,
) -> Option<&'a Fast2DUnit<'b>> {
    if cache.as_ref().map(|(cached, _)| *cached) != Some(sampler) {
        *cache = Some((sampler, samplers.fast_2d_unit(sampler)));
    }
    cache.as_ref().and_then(|(_, unit)| unit.as_ref())
}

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
    fast_2d: &Fast2DTable<'_>,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
    mut discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let consts = &tape.consts;
    // Every temporary lane is written before it is read, so the shared file needs no zeroing.
    let mut fast_unit: Option<(u8, Option<Fast2DUnit<'_>>)> = None;
    let mut run_ctx = RunCtx {
        deltas: UvDeltas::none(),
        inputs,
        consts,
        active,
    };
    if FUSED && tape.uv_delta_count != 0 {
        run_ctx.deltas.resolve_into(tape, uniforms);
    }
    let cache_fast_unit = FUSED || tape.multi_sample();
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
            // A pre-resolved table already holds this draw's units, so no batch resolves.
            let unit = if fast_2d.mask != 0 {
                fast_2d.get(sampler)
            } else {
                cached_fast_unit(&mut fast_unit, samplers, sampler)
            };
            if kind == K_SAMPLE2D_MADD {
                if op.kind() & 0x80 != 0 {
                    let regs = &mut *tape_regs;
                    let used = fused_uv_run(regs, op, ops, cur_pos, uv_i, tape, &run_ctx, unit);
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
        // Rare extended forms (`kind & 0x80`) share one outlined ladder, so the hot arms
        // below keep only their common form.
        if op.kind() & 0x80 != 0 && has_ext_form(kind) {
            if !tape_ext_arm::<N>(regs, op, inputs, uniforms, consts, samplers, active, aux) {
                return false;
            }
            continue;
        }
        match kind {
            K_SAMPLE2D => {
                let sampler = op.c();
                let unit = if fast_2d.mask != 0 {
                    fast_2d.get(sampler)
                } else if cache_fast_unit {
                    cached_fast_unit(&mut fast_unit, samplers, sampler)
                } else {
                    None
                };
                tape_sample2d(
                    regs,
                    op.head_key(),
                    sampler,
                    inputs,
                    uniforms,
                    consts,
                    samplers,
                    active,
                    unit,
                );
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
            K_VMULS => {
                if !tape_vmuls(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VADD | K_VSUB | K_VMUL => {
                if !tape_vbin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_SUB | K_ADD | K_MUL | K_DIV | K_MAX | K_MIN => {
                let ok = if op.kind() & 0x60 == 0 {
                    scalar_bin_temps(regs, op.head_key(), kind)
                        || tape_scalar_bin_head(regs, op.head_key(), inputs, uniforms, consts)
                } else {
                    tape_vbin(regs, op, inputs, uniforms, consts)
                };
                if !ok {
                    return false;
                }
            }
            K_VFMADDS => {
                if !tape_vfmadds(regs, op.head_key(), op.c(), inputs, uniforms, consts) {
                    return false;
                }
            }
            K_MULADD => {
                if !tape_vfmadds(regs, op.head_key(), op.c(), inputs, uniforms, consts) {
                    return false;
                }
            }
            K_DOT3 => {
                if !tape_dot3(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_DOT3_MAX => {
                if !tape_dot3_max(regs, op, inputs, uniforms, consts) {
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

/// True for the tape kinds whose `kind & 0x80` bit selects an extended op form.
#[inline(always)]
fn has_ext_form(kind: u8) -> bool {
    let vector = matches!(kind, K_VMULS | K_VADD | K_VSUB | K_VMUL);
    let scalar = matches!(kind, K_SUB | K_ADD | K_MUL | K_DIV | K_MAX | K_MIN);
    vector || scalar || matches!(kind, K_MULADD | K_DOT3_MAX)
}

/// Tries the multi-tap shifted-sample run for one fused UV tap; outlined so the fused
/// dispatch keeps no run slices, delta checks or packed-uv locals live. Returns the number
/// of ops the run consumed, or 0 when the single-tap path must run instead.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fused_uv_run(
    regs: &mut TapeRegs,
    op: &MicroOp,
    ops: &[MicroOp],
    cur_pos: usize,
    uv_i: usize,
    tape: &MicroTape,
    run_ctx: &RunCtx<'_>,
    unit: Option<&Fast2DUnit<'_>>,
) -> usize {
    if unit.is_none()
        || !run_ctx.deltas.all_scalar
        || op.a() >> 6 != SRC_INPUT
        || op.b() >> 6 != SRC_INPUT
        || op.c() < (SRC_CONST << 6)
    {
        return 0;
    }
    let run = ops.get(cur_pos..).unwrap_or(&[]);
    let uv = tape.uv_ops.get(uv_i..).unwrap_or(&[]);
    tape_sample2d_madd_uv_run(regs, run, uv, run_ctx, unit)
}

/// Outlined ladder for the rare extended (`kind & 0x80`) op forms and the `K_DOT3_MAX`
/// extension dispatch, so the hot arms keep only their common form.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_ext_arm<const N: usize>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let kind = op.kind() & 0x1f;
    match kind {
        K_VMULS | K_VADD | K_VSUB | K_VMUL => tape_vmul_chain(regs, op, inputs, uniforms, consts),
        K_SUB | K_ADD | K_MUL | K_DIV | K_MAX | K_MIN => {
            if kind == K_MIN {
                tape_vec_clamp_s(regs, op, inputs, uniforms, consts)
            } else {
                tape_smoothstep(regs, op, inputs, uniforms, consts)
            }
        }
        K_MULADD => {
            tape_sin_madd(regs, op, inputs, uniforms, consts);
            true
        }
        _ => tape_ext_dispatch::<N>(regs, op, inputs, uniforms, consts, samplers, active, aux),
    }
}

type TapeExtFn = fn(
    &mut TapeRegs,
    &MicroOp,
    &[Lane16],
    &[f32],
    &[f32; MAX_TAPE_CONSTS],
    &dyn TextureSampler,
    &Lane16,
) -> bool;

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_reflect3_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    _samplers: &dyn TextureSampler,
    _active: &Lane16,
) -> bool {
    tape_reflect3(regs, op, inputs, uniforms, consts)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sincos_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    _samplers: &dyn TextureSampler,
    _active: &Lane16,
) -> bool {
    tape_sincos(regs, op, inputs, uniforms, consts)
}

/// Runtime-indexed dispatch so `wasm-opt` cannot single-caller inline the outlined helpers.
const TAPE_EXT: [TapeExtFn; 6] = [
    tape_reflect3_entry,
    tape_sincos_entry,
    tape_sample2d_lod,
    tape_sample_cube,
    tape_sample_cube_lod,
    tape_sample2d_shadow,
];

/// Outlined dispatch for the extension ops past the original vector range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_ext_extra(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) -> bool {
    let code = op.c();
    if !(EXT_REFLECT3..=EXT_SAMPLE2D_SHADOW).contains(&code) {
        return false;
    }
    let Some(run) = TAPE_EXT.get(usize::from(code - EXT_REFLECT3)) else {
        return false;
    };
    run(regs, op, inputs, uniforms, consts, samplers, active)
}

/// Outlined dispatch for the `K_DOT3_MAX` extension ladder.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_ext_dispatch<const N: usize>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    aux: Option<&TapeAux<'_>>,
) -> bool {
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
        code if (EXT_VSTEPS..=EXT_VSTEPR).contains(&code) && op.kind() & 0x60 == 0 => {
            if !tape_scalar_step(regs, op.head_key(), code, inputs, uniforms, consts) {
                return false;
            }
        }
        code if (EXT_VMAXS..=EXT_VDIVR).contains(&code) => {
            if !tape_vec_bin_s_extra(regs, op, inputs, uniforms, consts) {
                return false;
            }
        }
        code if (EXT_REFLECT3..=EXT_SAMPLE2D_SHADOW).contains(&code) => {
            if !tape_ext_extra(regs, op, inputs, uniforms, consts, samplers, active) {
                return false;
            }
        }
        _ => return false,
    }
    true
}

/// Resolves one lane of a contiguous operand run, matching the tape's operand encoding.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_run_lane(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    let base = (src & 63) as usize + off;
    match src >> 6 {
        SRC_TEMP => regs[base & mask],
        SRC_INPUT => inputs
            .get(base)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src) ^ (off as u32)))),
        SRC_UNIFORM => Lane16::splat_f32(
            uniforms
                .get(base)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src) ^ (off as u32))),
        ),
        _ => Lane16::splat_f32(consts[base & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Resolves one quad of a contiguous operand run, matching the tape's operand encoding.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_run_quad(
    src: u8,
    off: usize,
    q: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane4 {
    let base = (src & 63) as usize + off;
    match src >> 6 {
        SRC_TEMP => regs[base & mask].0[q & 3],
        SRC_INPUT => inputs.get(base).map_or_else(
            || Lane4::splat_f32(f32::from_bits(u32::from(src) ^ (off as u32) ^ (q as u32))),
            |v| v.0[q & 3],
        ),
        SRC_UNIFORM => uniforms.get(base).map_or_else(
            || Lane4::splat_f32(f32::from_bits(u32::from(src) ^ (off as u32) ^ (q as u32))),
            |&v| Lane4::splat_f32(v),
        ),
        _ => Lane4::splat_f32(consts[base & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Merges a sampled batch into `regs[dst..dst + 4]` for the active lanes, matching the VM's
/// `write_batch_ref` window select.
#[inline(always)]
fn tape_store_sampled(regs: &mut TapeRegs, dst: usize, active: &Lane16, sampled: &[Lane16; 4]) {
    for k in 0..4 {
        let old = regs[dst + k];
        regs[dst + k] = Lane16::select(*active, sampled[k], old);
    }
}

/// Evaluates `reflect(i, n)` for two three-lane runs into a three-lane destination.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_reflect3(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 3 > MAX_TEMPS {
        return false;
    }
    for q in 0..4 {
        let i0 = tape_run_quad(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
        let i1 = tape_run_quad(op.a(), 1, q, regs, mask, inputs, uniforms, consts);
        let i2 = tape_run_quad(op.a(), 2, q, regs, mask, inputs, uniforms, consts);
        let n0 = tape_run_quad(op.b(), 0, q, regs, mask, inputs, uniforms, consts);
        let n1 = tape_run_quad(op.b(), 1, q, regs, mask, inputs, uniforms, consts);
        let n2 = tape_run_quad(op.b(), 2, q, regs, mask, inputs, uniforms, consts);
        let s = Lane4::splat_f32(2.0).mul(n0.mul(i0).add(n1.mul(i1)).add(n2.mul(i2)));
        regs[dst].0[q] = i0.sub(s.mul(n0));
        regs[dst + 1].0[q] = i1.sub(s.mul(n1));
        regs[dst + 2].0[q] = i2.sub(s.mul(n2));
    }
    true
}

/// Evaluates `SinCos` into two adjacent tape temporaries, matching the VM's `sin_cos`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sincos(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 2 > MAX_TEMPS {
        return false;
    }
    for q in 0..4 {
        let x = tape_run_quad(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
        let (s, c) = x.sin_cos();
        regs[dst].0[q] = s;
        regs[dst + 1].0[q] = c;
    }
    true
}

/// Evaluates `Sample2DLod`, matching the VM's `sample_2d_lod_16` merge.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_lod(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 4 > MAX_TEMPS {
        return false;
    }
    let u = tape_run_lane(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let v = tape_run_lane(op.a(), 1, regs, mask, inputs, uniforms, consts);
    let lod = tape_run_lane(op.a(), 2, regs, mask, inputs, uniforms, consts);
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_2d_lod_16(op.b(), &u, &v, &lod, active, &mut sampled);
    tape_store_sampled(regs, dst, active, &sampled);
    true
}

/// Evaluates `SampleCube`, matching the VM's `sample_cube_16` merge.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample_cube(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 4 > MAX_TEMPS {
        return false;
    }
    let x = tape_run_lane(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let y = tape_run_lane(op.a(), 1, regs, mask, inputs, uniforms, consts);
    let z = tape_run_lane(op.a(), 2, regs, mask, inputs, uniforms, consts);
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_cube_16(op.b(), &x, &y, &z, active, &mut sampled);
    tape_store_sampled(regs, dst, active, &sampled);
    true
}

/// Evaluates `SampleCubeLod`, matching the VM's `sample_cube_lod_16` merge.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample_cube_lod(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 4 > MAX_TEMPS {
        return false;
    }
    let x = tape_run_lane(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let y = tape_run_lane(op.a(), 1, regs, mask, inputs, uniforms, consts);
    let z = tape_run_lane(op.a(), 2, regs, mask, inputs, uniforms, consts);
    let lod = tape_run_lane(op.a(), 3, regs, mask, inputs, uniforms, consts);
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_cube_lod_16(usize::from(op.b()), &x, &y, &z, &lod, active, &mut sampled);
    tape_store_sampled(regs, dst, active, &sampled);
    true
}

/// Evaluates `Sample2DShadow`, matching the VM's active-lane select.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_shadow(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 1 > MAX_TEMPS {
        return false;
    }
    let u = tape_run_lane(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let v = tape_run_lane(op.a(), 1, regs, mask, inputs, uniforms, consts);
    let ref_z = tape_run_lane(op.a(), 2, regs, mask, inputs, uniforms, consts);
    let value = samplers.sample_2d_shadow_16(usize::from(op.b()), &u, &v, &ref_z, active);
    let old = regs[dst];
    regs[dst] = Lane16::select(*active, value, old);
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
    fast_2d: &Fast2DTable<'_>,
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
        fast_2d,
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
    fast_2d: &Fast2DTable<'_>,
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
                tape, ops, inputs, uniforms, samplers, fast_2d, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<16, false>(
                tape, ops, inputs, uniforms, samplers, fast_2d, active, outs, mask, tape_regs, aux,
            )
        }
    } else {
        let mask = discard_mask;
        if tape.has_fused() {
            eval_tape_ops::<32, true>(
                tape, ops, inputs, uniforms, samplers, fast_2d, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<32, false>(
                tape, ops, inputs, uniforms, samplers, fast_2d, active, outs, mask, tape_regs, aux,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::math::{Lane16, Lane4};
    use crate::texture::Fast2DUnit;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, TextureSampler};
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};
    use crate::shader::CompiledProgram;

    struct ParitySampler;

    impl TextureSampler for ParitySampler {
        fn sample_2d(&self, s: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            let (us, vs) = (u.to_f32s(), v.to_f32s());
            let k = f32::from(s) * 0.125 + 0.25;
            let mut out = [Lane4::zero(); 4];
            for (l, (a, b)) in us.into_iter().zip(vs).enumerate() {
                let (x, y) = (a * 7.0 + k, b * 5.0 + k * 0.5);
                let frac = |t: f32| t - t.floor();
                let px = [frac(x), frac(y), frac(x * y), frac(x + y + 0.5)];
                for (ch, value) in px.into_iter().enumerate() {
                    let mut lanes = out[ch].to_f32s();
                    lanes[l] = value;
                    out[ch] = Lane4::from_f32s(lanes[0], lanes[1], lanes[2], lanes[3]);
                }
            }
            out
        }

        fn sample_2d_lod(&self, s: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            let mut out = self.sample_2d(s, u, v);
            let ls = lod.to_f32s();
            for (ch, value) in out.iter_mut().enumerate() {
                let mut lanes = value.to_f32s();
                for (l, lv) in ls.iter().enumerate() {
                    lanes[l] = (lanes[l] + lv * 0.25 + ch as f32 * 0.01).clamp(0.0, 1.0);
                }
                *value = Lane4::from_f32s(lanes[0], lanes[1], lanes[2], lanes[3]);
            }
            out
        }

        fn sample_cube(&self, s: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            self.sample_2d(s, x, y.add(z.mul(Lane4::splat_f32(0.5))))
        }

        fn texel_fetch_2d(&self, s: u8, x: Lane4, y: Lane4, _lod: Lane4) -> [Lane4; 4] {
            self.sample_2d(s, x, y)
        }

        fn texture_size_2d(&self, _slot: u8, _lod: i32) -> (f32, f32) {
            (8.0, 8.0)
        }

        fn sample_2d_shadow_16(
            &self,
            slot: usize,
            u: &Lane16,
            v: &Lane16,
            ref_z: &Lane16,
            _active: &Lane16,
        ) -> Lane16 {
            let bias = (slot & 0xff) as f32 * 0.03125;
            let t = (*u).add(*v).add(*ref_z).add(Lane16::splat_f32(bias));
            t.ge(Lane16::splat_f32(0.5)).and(Lane16::splat_f32(1.0))
        }
    }

    fn program(vs: &str, fs: &str, api: GlApi, attribs: &[(&str, u32)]) -> CompiledProgram {
        let attrs: Vec<(String, u32)> = attribs
            .iter()
            .map(|&(name, loc)| (name.to_string(), loc))
            .collect();
        compile_and_link(vs, fs, api, &attrs).expect("program links")
    }

    fn mix(seed: u32) -> f32 {
        let x = seed.wrapping_mul(2_654_435_761).rotate_left(7);
        (x & 0xFFFF) as f32 / 65_535.0
    }

    fn uniforms_for(prog: &CompiledProgram) -> Vec<f32> {
        let mut u = vec![0.0f32; prog.fs_uniform_f32s as usize];
        for d in &prog.uniforms {
            let Some(off) = d.fs_offset else { continue };
            if d.ty.is_sampler() {
                continue;
            }
            let per = d.ty.scalar_count();
            let elems = d.array_len.max(1) as usize;
            let stride = if d.array_stride == 0 {
                per
            } else {
                d.array_stride as usize
            };
            for e in 0..elems {
                for k in 0..per {
                    let v = 0.2 + mix(off as u32 + (e * 17 + k * 31) as u32) * 0.8;
                    if let Some(slot) = u.get_mut(off as usize + e * stride + k) {
                        *slot = v;
                    }
                }
            }
        }
        u
    }

    fn inputs_for(prog: &CompiledProgram) -> Vec<Lane16> {
        (0..prog.total_varying_slots as usize)
            .map(|slot| {
                Lane16::from_array(core::array::from_fn(|lane| {
                    let v = mix((slot * 29 + lane * 7) as u32) * 2.0 - 1.0;
                    if (slot + lane) % 4 == 0 {
                        v * 0.25
                    } else {
                        v
                    }
                }))
            })
            .collect()
    }

    fn lane16_bits(v: Lane16) -> u16 {
        let mut bits = 0u16;
        for (q, quad) in v.0.iter().enumerate() {
            bits |= (quad.bitmask() as u16) << (q * 4);
        }
        bits
    }

    fn mask_from_bits(bits: u16) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(core::array::from_fn(|l| {
                if bits & (1 << (q * 4 + l)) != 0 {
                    u32::MAX
                } else {
                    0
                }
            }))
        }))
    }

    fn check_parity(prog: &CompiledProgram, kernel: &NativeFragKernel, rounds: u32) {
        let sampler = ParitySampler;
        let mut vm = ShaderVm::new();
        let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
        let frag_y = Lane16::from_array(core::array::from_fn(|i| 16.0 - (i / 8) as f32 - 0.5));
        let aux = TapeAux {
            frag_x: &frag_x.0,
            frag_y: &frag_y.0,
            deriv_scale: 1.0,
        };
        let builtins = FragmentBuiltins {
            frag_coord_x: frag_x,
            frag_coord_y: frag_y,
            frag_coord_z: Lane16::splat_f32(0.5),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        let uniforms = uniforms_for(prog);
        let inputs = inputs_for(prog);
        for round in 0..rounds {
            let active = if round % 3 == 0 {
                mask_from_bits(0x3653)
            } else {
                Lane16::all_ones()
            };
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            let alive = vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &builtins,
                &inputs,
                active,
                &mut vm_out,
            );
            let mut native_out = [[Lane16::zero(); 4]; 1];
            let mut discard_mask = 0u16;
            let mut regs = [Lane16::zero(); 32];
            let ok = if kernel.uses_discard() {
                kernel.eval_color_discard_ctx(
                    &inputs,
                    &uniforms,
                    &sampler,
                    active,
                    &mut native_out,
                    &mut discard_mask,
                    &mut regs,
                    Some(&aux),
                )
            } else {
                kernel.eval_color_ctx(
                    &inputs,
                    &uniforms,
                    &sampler,
                    active,
                    &mut native_out,
                    &mut regs,
                    Some(&aux),
                )
            };
            assert!(ok, "native kernel fell back to the VM on round {round}");
            let active_bits = lane16_bits(active);
            if kernel.uses_discard() {
                let want = active_bits & !lane16_bits(alive);
                assert_eq!(discard_mask, want, "discard mask differs on round {round}");
            }
            for ch in 0..4 {
                let native = native_out[0][ch].to_array().map(f32::to_bits);
                let expected = vm_out[0][ch].to_array().map(f32::to_bits);
                for lane in 0..16 {
                    if active_bits & (1 << lane) == 0 || discard_mask & (1 << lane) != 0 {
                        continue;
                    }
                    assert_eq!(
                        native[lane], expected[lane],
                        "channel {ch} lane {lane} round {round}"
                    );
                }
            }
        }
    }

    const QUAD_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;

    const DEFERRED_LIGHT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uProj;
uniform mat4 uModel;
void main() {
  gl_Position = uProj * uModel * vec4(aPos, 1.0);
}"#;

    const DEFERRED_LIGHT_FS: &str = r#"#version 300 es
precision highp float;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalPos;
uniform vec2 uInvRes;
uniform vec2 uProjScale;
uniform vec3 uLightPosView;
uniform vec3 uLightDir;
uniform vec3 uLightColor;
uniform float uRange;
uniform float uCosInner;
uniform float uCosOuter;
out vec4 fragColor;
void main() {
  vec2 uv = gl_FragCoord.xy * uInvRes;
  vec4 albedo = texture(uAlbedo, uv);
  if (albedo.a < 0.5) {
    discard;
  }
  vec4 np = texture(uNormalPos, uv);
  float d = np.a;
  vec2 ndc = uv * 2.0 - 1.0;
  vec3 p = vec3(ndc.x * d / uProjScale.x, ndc.y * d / uProjScale.y, -d);
  vec3 N = normalize(np.xyz);
  vec3 toLight = uLightPosView - p;
  float dist = length(toLight);
  vec3 L = toLight / max(dist, 0.0001);
  float att = clamp(1.0 - dist / uRange, 0.0, 1.0);
  att *= att;
  vec3 fromLight = -L;
  float cosAngle = dot(fromLight, uLightDir);
  float spot = smoothstep(uCosOuter, uCosInner, cosAngle);
  float diff = max(dot(N, L), 0.0);
  float halo = max(dot(N, L) * 0.5 + 0.5, 0.0);
  vec3 contrib = albedo.rgb * uLightColor * (diff + 0.15 * halo) * att * spot;
  fragColor = vec4(contrib, 0.0);
}"#;

    const CUBE_SKY_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
out vec3 vDir;
void main() {
  vDir = aPos;
  gl_Position = uViewProj * vec4(aPos * 20.0, 1.0);
}"#;
    const CUBE_SKY_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vDir;
uniform samplerCube uEnv;
out vec4 fragColor;
void main() {
  fragColor = texture(uEnv, normalize(vDir));
}"#;
    const CUBE_SPHERE_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vNormal = aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;
    const CUBE_SPHERE_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uEnv;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 I = normalize(vWorld - uEye);
  vec3 N = normalize(vNormal);
  vec3 R = reflect(I, N);
  fragColor = vec4(texture(uEnv, R).rgb, 1.0);
}"#;

    const GLASS_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}"#;
    const GLASS_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uEnv;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform float uIor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = normalize(uEye - vWorld);
  vec3 I = -V;
  float ndv = max(dot(N, V), 0.0);
  vec3 refrR = refract(I, N, 1.0 / (uIor - 0.06));
  vec3 refrG = refract(I, N, 1.0 / uIor);
  vec3 refrB = refract(I, N, 1.0 / (uIor + 0.06));
  vec3 refrCol = vec3(
    texture(uEnv, refrR).r,
    texture(uEnv, refrG).g,
    texture(uEnv, refrB).b
  );
  vec3 R = reflect(I, N);
  vec3 reflCol = texture(uEnv, R).rgb;
  float fresnel = 0.04 + 0.96 * pow(1.0 - ndv, 5.0);
  vec3 col = mix(refrCol * 1.15, reflCol, fresnel);
  vec3 L = normalize(uLightDir);
  vec3 H = normalize(L + V);
  float spec = pow(max(dot(N, H), 0.0), 72.0);
  col += vec3(1.0, 0.98, 0.94) * spec * 1.4;
  float alpha = clamp(0.42 + fresnel * 0.5 + spec, 0.0, 1.0);
  fragColor = vec4(col * alpha, alpha);
}"#;

    const SHADOW_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec4 vShadowCoord;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}"#;
    const SHADOW_FS: &str = r#"#version 300 es
precision highp float;
in vec4 vShadowCoord;
in vec3 vWorld;
uniform highp sampler2DShadow uShadow;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  proj.z -= 0.003;
  float lit = texture(uShadow, vec3(proj.xy, proj.z));
  float shade = 0.3 + 0.7 * lit;
  vec3 col = uBaseColor * shade + vec3(0.02, 0.02, 0.03);
  fragColor = vec4(col, 1.0);
}"#;

    const STEP_SINCOS_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
out vec4 fragColor;
void main() {
  float s = sin(vUv.x);
  float c = cos(vUv.x);
  float t = step(0.25, vUv.y);
  fragColor = vec4(vec3(s * c, t, 0.5), 1.0);
}"#;

    const LOD_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
out vec3 vDir;
void main() {
  vDir = aPos;
  gl_Position = vec4(aPos, 1.0);
}"#;
    const LOD_2D_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vDir;
uniform sampler2D uTex;
uniform float uLod;
out vec4 fragColor;
void main() {
  fragColor = textureLod(uTex, vDir.xy, uLod);
}"#;
    const LOD_CUBE_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vDir;
uniform samplerCube uEnv;
uniform float uLod;
out vec4 fragColor;
void main() {
  fragColor = textureLod(uEnv, normalize(vDir), uLod);
}"#;

    #[test]
    fn deferred_spotlights_light_pass_is_a_discard_aux_tape_and_matches_the_vm() {
        let prog = program(
            DEFERRED_LIGHT_VS,
            DEFERRED_LIGHT_FS,
            GlApi::WebGl2,
            &[("aPos", 0)],
        );
        assert!(prog.fs.reflection.uses_discard);
        assert_eq!(
            recognize(&prog, true),
            None,
            "default recognize rejects discard"
        );
        let kernel = recognize_opts(&prog, true, true).expect("discard light pass recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        assert!(tape.has_discard());
        assert!(tape.uses_aux());
        check_parity(&prog, &kernel, 8);
        let inputs = inputs_for(&prog);
        let uniforms = uniforms_for(&prog);
        let mut outs = [[Lane16::zero(); 4]; 1];
        let mut mask = 0u16;
        assert!(!kernel.eval_color_discard(
            &inputs,
            &uniforms,
            &ParitySampler,
            Lane16::all_ones(),
            &mut outs,
            &mut mask,
            &mut [Lane16::zero(); 32],
        ));
    }

    type ShaderCase<'a> = (&'a str, &'a str, &'a str, &'a [(&'a str, u32)]);

    #[test]
    fn cube_shadow_lod_and_skinning_shaders_are_micro_tapes_and_match_the_vm() {
        let cases: [ShaderCase; 7] = [
            ("cube_sky", CUBE_SKY_VS, CUBE_SKY_FS, &[("aPos", 0)]),
            (
                "cube_sphere",
                CUBE_SPHERE_VS,
                CUBE_SPHERE_FS,
                &[("aPos", 0), ("aNormal", 1)],
            ),
            ("glass", GLASS_VS, GLASS_FS, &[("aPos", 0), ("aNormal", 1)]),
            ("shadow", SHADOW_VS, SHADOW_FS, &[("aPos", 0)]),
            ("step_sincos", QUAD_VS, STEP_SINCOS_FS, &[("aPos", 0)]),
            ("lod_2d", LOD_VS, LOD_2D_FS, &[("aPos", 0)]),
            ("lod_cube", LOD_VS, LOD_CUBE_FS, &[("aPos", 0)]),
        ];
        for (name, vs, fs, attribs) in cases {
            let prog = program(vs, fs, GlApi::WebGl2, attribs);
            let kernel = recognize(&prog, true)
                .unwrap_or_else(|| panic!("{name} must recognize as a native kernel"));
            assert!(
                matches!(kernel, NativeFragKernel::Micro(_)),
                "{name} must be a micro tape"
            );
            check_parity(&prog, &kernel, 4);
        }
    }

    fn clamp_chain_source(steps: usize) -> String {
        let mut fs = String::from(
            "#version 300 es\nprecision highp float;\nin vec2 vUv;\nuniform float uK;\n\
             uniform sampler2D uTex;\nout vec4 fragColor;\nvoid main() {\n\
             \x20 float den = vUv.y + uK;\n  float acc = vUv.x + texture(uTex, vUv).r * 0.001;\n",
        );
        for _ in 0..steps {
            fs.push_str("  acc = clamp((acc - 0.1) / den, 0.0, 1.0);\n");
        }
        fs.push_str("  fragColor = vec4(acc, vUv.y, 0.0, 1.0);\n}\n");
        fs
    }

    #[test]
    fn tape_cap_applies_after_fusion() {
        let prog = program(QUAD_VS, &clamp_chain_source(45), GlApi::WebGl2, &[]);
        assert!(
            prog.fs.ops.len() > MAX_TAPE_OPS,
            "pre-fusion IR has {} ops",
            prog.fs.ops.len()
        );
        let kernel = recognize(&prog, true).expect("fused chain fits the tape");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
        check_parity(&prog, &kernel, 2);
        let wide = program(QUAD_VS, &clamp_chain_source(130), GlApi::WebGl2, &[]);
        assert_eq!(
            recognize(&wide, true),
            None,
            "post-fusion tapes past MAX_TAPE_OPS stay on the VM"
        );
    }

    struct UnitProbe<'a> {
        inner: &'a crate::texture::BoundSamplers<'a>,
        resolves: core::cell::Cell<u32>,
        disable: bool,
    }

    impl TextureSampler for UnitProbe<'_> {
        fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
            self.resolves.set(self.resolves.get() + 1);
            if self.disable {
                None
            } else {
                self.inner.fast_2d_unit(sampler)
            }
        }

        fn sample_2d_16(
            &self,
            sampler: u8,
            u: &Lane16,
            v: &Lane16,
            active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.inner.sample_2d_16(sampler, u, v, active, out);
        }

        fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            self.inner.sample_2d(sampler, u, v)
        }

        fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.inner.sample_2d_lod(sampler, u, v, lod)
        }

        fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            self.inner.sample_cube(sampler, x, y, z)
        }

        fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.inner.texel_fetch_2d(sampler, x, y, lod)
        }

        fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
            self.inner.texture_size_2d(sampler, lod)
        }
    }

    fn unit_texture(seed: u8) -> crate::texture::Texture {
        use crate::texture::{TexDataType, TexFormat, Texture, TextureTarget, UnpackParams};
        let mut bytes = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                bytes.extend_from_slice(&[
                    (x * 7 + y * 13 + u32::from(seed)) as u8,
                    (x * 29 + y * 3 + u32::from(seed) * 5) as u8,
                    (x ^ (y * 5) ^ u32::from(seed)) as u8,
                    255,
                ]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            32,
            32,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    /// Two samplers with two taps each in one unfused tape resolve each unit once, and the
    /// `fast_2d_unit` miss path stays bit-exact with the VM.
    #[test]
    fn unfused_multi_sampler_taps_cache_one_unit_per_sampler() {
        use crate::texture::{BoundSamplers, SamplerState};
        const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uA;
uniform sampler2D uB;
out vec4 fragColor;
void main() {
  vec4 a = texture(uA, vUv);
  vec4 c = texture(uA, vUv + vec2(0.05, 0.0));
  vec4 b = texture(uB, vUv);
  vec4 d = texture(uB, vUv + vec2(0.0, 0.05));
  fragColor = vec4(a.r + b.r + c.r + d.r, a.g + c.g, b.g + d.g, a.a);
}
"#;
        let prog = program(QUAD_VS, FS, GlApi::WebGl2, &[]);
        let kernel = recognize(&prog, true).expect("two-sampler tape recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(!tape.has_fused(), "taps must stay unfused");
        assert!(ops
            .iter()
            .any(|op| op.kind() & 0x1f == K_SAMPLE2D && op.c() == 0));
        assert!(ops
            .iter()
            .any(|op| op.kind() & 0x1f == K_SAMPLE2D && op.c() == 1));

        let tex_a = unit_texture(1);
        let tex_b = unit_texture(9);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex_a, SamplerState::default()));
        assert!(bound.bind(1, &tex_b, SamplerState::default()));
        let uniforms = uniforms_for(&prog);
        let inputs = inputs_for(&prog);
        let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
        let frag_y = Lane16::from_array(core::array::from_fn(|i| 16.0 - (i / 8) as f32 - 0.5));
        let aux = TapeAux {
            frag_x: &frag_x.0,
            frag_y: &frag_y.0,
            deriv_scale: 1.0,
        };
        let builtins = FragmentBuiltins {
            frag_coord_x: frag_x,
            frag_coord_y: frag_y,
            frag_coord_z: Lane16::splat_f32(0.5),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        let active = mask_from_bits(0x3653);
        let mut vm = ShaderVm::new();
        for disable in [false, true] {
            let probe = UnitProbe {
                inner: &bound,
                resolves: core::cell::Cell::new(0),
                disable,
            };
            vm.init_draw(&prog.fs, &uniforms, &probe);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            let _alive = vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &probe,
                &builtins,
                &inputs,
                active,
                &mut vm_out,
            );
            probe.resolves.set(0);
            let mut native_out = [[Lane16::zero(); 4]; 1];
            let mut regs = [Lane16::zero(); 32];
            assert!(kernel.eval_color_ctx(
                &inputs,
                &uniforms,
                &probe,
                active,
                &mut native_out,
                &mut regs,
                Some(&aux),
            ));
            assert_eq!(
                probe.resolves.get(),
                2,
                "one resolve per sampler (disable={disable})"
            );
            let active_bits = lane16_bits(active);
            for ch in 0..4 {
                let native = native_out[0][ch].to_array().map(f32::to_bits);
                let expected = vm_out[0][ch].to_array().map(f32::to_bits);
                for lane in 0..16 {
                    if active_bits & (1 << lane) == 0 {
                        continue;
                    }
                    assert_eq!(
                        native[lane], expected[lane],
                        "channel {ch} lane {lane} disable={disable}"
                    );
                }
            }
        }
    }

    const VIDEO_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uVideo;
uniform mat3 uColorMatrix;
uniform float uSaturation;
out vec4 fragColor;
void main() {
  vec3 c = texture(uVideo, vUv).rgb;
  vec3 m = uColorMatrix * c;
  float luma = dot(m, vec3(0.2126, 0.7152, 0.0722));
  vec3 sat = mix(vec3(luma), m, uSaturation);
  vec2 q = vUv - 0.5;
  float vig = clamp(1.0 - dot(q, q) * 1.25, 0.0, 1.0);
  vec3 col = clamp(sat * vig, 0.0, 1.0);
  col = col * (1.1 - 0.1 * col);
  fragColor = vec4(col, 1.0);
}"#;

    const SKIN_PCF_GROUND_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vWorld;
out vec4 vShadowCoord;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}"#;

    const SKIN_PCF_GROUND_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec4 vShadowCoord;
uniform sampler2D uShadowMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
float interleavedGradientNoise(vec2 p) {
  vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
  return fract(magic.z * fract(dot(p, magic.xy)));
}
float unpackDepth(vec4 v) {
  return dot(v, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
float pcf5(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float angle = interleavedGradientNoise(fragCoord) * 6.2831853;
  float s = sin(angle);
  float c = cos(angle);
  vec2 r = vec2(c, s) * texel * 1.5;
  float sum = 0.0;
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy)));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.x, r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.y, r.x))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.x, -r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.y, -r.x))));
  return sum * 0.2;
}
void main() {
  vec3 N = normalize(vec3(0.0, 1.0, 0.0));
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  float shadow = pcf5(proj, 0.003, gl_FragCoord.xy);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff * shadow) + vec3(0.3, 0.32, 0.35) * sp * shadow;
  fragColor = vec4(col, 1.0);
}"#;

    fn two_d_sample_count(tape: &MicroTape) -> usize {
        tape.ops[..usize::from(tape.len)]
            .iter()
            .filter(|op| {
                matches!(
                    op.kind() & 0x1f,
                    K_SAMPLE2D | K_SAMPLE2D_MULS | K_SAMPLE2D_MADD
                )
            })
            .count()
    }

    /// Single-tap tapes skip the per-batch `Fast2DUnit` cache; multi-tap tapes enable it.
    #[test]
    fn multi_sample_flag_marks_multi_tap_tapes_only() {
        let video = program(QUAD_VS, VIDEO_FS, GlApi::WebGl2, &[("aPos", 0)]);
        let kernel = recognize(&video, true).expect("video texupload tape recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        assert_eq!(two_d_sample_count(&tape), 1, "video texupload has one tap");
        assert!(!tape.has_fused(), "video texupload is unfused");
        assert!(
            !tape.multi_sample(),
            "single-tap tape must skip Fast2DUnit caching"
        );

        let ground = program(
            SKIN_PCF_GROUND_VS,
            SKIN_PCF_GROUND_FS,
            GlApi::WebGl2,
            &[("aPos", 0)],
        );
        let kernel = recognize(&ground, true).expect("skinning pcf ground tape recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        assert_eq!(two_d_sample_count(&tape), 5, "skinning pcf has five taps");
        assert!(!tape.has_fused(), "skinning pcf ground is unfused");
        assert!(
            tape.multi_sample(),
            "five-tap tape must enable Fast2DUnit caching"
        );
    }
}
