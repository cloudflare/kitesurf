// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Trivial-shader classification, scalar origin tracking, and relation slots.

use super::*;

/// A scalar register's statically known origin, used to recognize trivial fragment shaders.
#[derive(Clone, Copy)]
pub(super) enum ScalarSrc {
    Const(u32),
    Uniform(u16),
    Input(u16),
    Sample {
        sampler: u8,
        u: u16,
        v: u16,
        channel: u8,
    },
}

pub(super) fn store_scalar(src: &mut [Option<ScalarSrc>], dst: u16, value: ScalarSrc) -> bool {
    match src.get_mut(dst as usize) {
        Some(slot) => {
            *slot = Some(value);
            true
        }
        None => false,
    }
}

/// Bitmask of the `builtin_id::*` slots `ops` loads (`1 << id`), for the VM's builtin-table
/// fast path.
pub(super) fn loaded_builtin_mask(ops: &[Op]) -> u16 {
    let mut mask = 0u16;
    for op in ops {
        if let Op::LoadBuiltin { id, .. } = *op {
            if id < 16 {
                mask |= 1u16 << id;
            }
        }
    }
    mask
}

/// Recognizes fragment shaders whose output is one constant, uniform, varying, or 2D sample,
/// so the rasterizer can skip the VM. Clears `reflection.trivial` otherwise.
#[inline(never)]
#[optimize(size)]
pub fn classify_trivial(shader: &mut CompiledShader) {
    shader.reflection.trivial = None;
    if shader.stage != ShaderStage::Fragment || shader.reflection.uses_discard {
        return;
    }
    // A `gl_FragColor = ...` shader ends in one lane-retiring `ReturnVec4`, not control flow.
    // Any other control op (mask push/pop, jump, discard, non-trailing return) rules it out.
    let body = match shader.ops.split_last() {
        Some((Op::ReturnVec4 { .. }, body)) => body,
        _ => &shader.ops[..],
    };
    let blocked = |op: &Op| op.is_control() || matches!(op, Op::Discard);
    if body.iter().chain(shader.setup_ops.iter()).any(blocked) {
        return;
    }
    let n = shader.num_regs;
    let mut src: Vec<Option<ScalarSrc>> = vec![None; n];
    for &(r, v) in &shader.const_inits {
        let i = r as usize;
        if i >= n || src[i].is_some() {
            return;
        }
        src[i] = Some(ScalarSrc::Const(v.to_bits()));
    }
    for &(r, idx) in &shader.uniform_inits {
        let i = r as usize;
        if i >= n || src[i].is_some() {
            return;
        }
        src[i] = Some(ScalarSrc::Uniform(idx));
    }

    let mut stores: [Option<u16>; 4] = [None; 4];
    let mut samples = 0usize;
    for op in shader.setup_ops.iter().chain(shader.ops.iter()) {
        match *op {
            Op::UniformSpan { .. } => {}
            Op::LoadInput { dst, slot } => {
                if !store_scalar(&mut src, dst, ScalarSrc::Input(slot)) {
                    return;
                }
            }
            Op::VecLoadInput { dst, slot, count } => {
                for c in 0..count as u16 {
                    let value = ScalarSrc::Input(slot.wrapping_add(c));
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::LoadConst { dst, idx } => {
                let Some(&bits) = shader.const_pool.get(idx as usize) else {
                    return;
                };
                if !store_scalar(&mut src, dst, ScalarSrc::Const(bits)) {
                    return;
                }
            }
            Op::Mov { dst, src: from } | Op::MaskedMov { dst, src: from } => {
                let Some(value) = src.get(from as usize).copied().flatten() else {
                    return;
                };
                if !store_scalar(&mut src, dst, value) {
                    return;
                }
            }
            Op::VecMov {
                count,
                dst,
                src: from,
            }
            | Op::VecMaskedMov {
                count,
                dst,
                src: from,
            } => {
                for c in 0..count as u16 {
                    let Some(value) = src.get(from.wrapping_add(c) as usize).copied().flatten()
                    else {
                        return;
                    };
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::Sample2D { dst, sampler, u, v } => {
                samples += 1;
                for c in 0..4u16 {
                    let value = ScalarSrc::Sample {
                        sampler,
                        u,
                        v,
                        channel: c as u8,
                    };
                    if !store_scalar(&mut src, dst.wrapping_add(c), value) {
                        return;
                    }
                }
            }
            Op::StoreOutput { slot, src: from } => {
                let Some(slot) = stores.get_mut(slot as usize) else {
                    return;
                };
                if slot.is_some() {
                    return;
                }
                *slot = Some(from);
            }
            Op::VecStoreOutput {
                slot,
                src: from,
                count,
            } => {
                for c in 0..count as u16 {
                    let Some(slot) = stores.get_mut(slot.wrapping_add(c) as usize) else {
                        return;
                    };
                    if slot.is_some() {
                        return;
                    }
                    *slot = Some(from.wrapping_add(c));
                }
            }
            Op::ReturnVec4 { src: base } => {
                for (c, slot) in stores.iter_mut().enumerate() {
                    if slot.is_some() {
                        return;
                    }
                    *slot = Some(base.wrapping_add(c as u16));
                }
            }
            _ => return,
        }
    }

    let mut values = [ScalarSrc::Const(0); 4];
    for (i, slot) in stores.iter().enumerate() {
        let Some(reg) = *slot else { return };
        let Some(value) = src.get(reg as usize).copied().flatten() else {
            return;
        };
        values[i] = value;
    }

    use ScalarSrc::*;
    if samples != 0 {
        classify_sampled(shader, &src, values, samples);
        return;
    }
    if let [Const(b0), Const(b1), Const(b2), Const(b3)] = values {
        shader.reflection.trivial = Some(TrivialFragment::ConstantColor([b0, b1, b2, b3]));
        return;
    }
    if let [Uniform(u0), Uniform(u1), Uniform(u2), Uniform(u3)] = values {
        if u1 == u0.wrapping_add(1) && u2 == u1.wrapping_add(1) && u3 == u2.wrapping_add(1) {
            shader.reflection.trivial = Some(TrivialFragment::UniformColor { uniform_offset: u0 });
        }
        return;
    }
    if let [Input(s0), Input(s1), Input(s2), Input(s3)] = values {
        if s1 == s0.wrapping_add(1) && s2 == s1.wrapping_add(1) && s3 == s2.wrapping_add(1) {
            shader.reflection.trivial = Some(TrivialFragment::VaryingColor { varying_slot: s0 });
        }
    }
}

/// Records the varying UV slot pair when every implicit-LOD sample is one `Sample2D` on
/// those slots, with no control flow, derivatives, or other implicit-LOD sampler ops.
#[inline(never)]
#[optimize(size)]
pub(super) fn classify_vrs_uv_slots(shader: &mut CompiledShader) {
    shader.reflection.vrs_uv_slots = None;
    if shader.stage != ShaderStage::Fragment {
        return;
    }
    let mut reg_input: Vec<Option<u16>> = vec![None; shader.num_regs];
    let mut uv: Option<(u16, u16)> = None;
    for op in &shader.ops {
        match *op {
            Op::LoadInput { dst, slot } => {
                if let Some(entry) = reg_input.get_mut(dst as usize) {
                    *entry = Some(slot);
                }
            }
            Op::VecLoadInput { dst, slot, count } => {
                for c in 0..u16::from(count) {
                    let at = dst.wrapping_add(c) as usize;
                    if let Some(entry) = reg_input.get_mut(at) {
                        *entry = Some(slot.wrapping_add(c));
                    }
                }
            }
            Op::Mov { dst, src } => {
                let value = reg_input.get(src as usize).copied().flatten();
                if let Some(entry) = reg_input.get_mut(dst as usize) {
                    *entry = value;
                }
            }
            Op::VecMov { dst, src, count } => {
                let count = usize::from(count);
                if count > 4 {
                    return;
                }
                let mut values = [None; 4];
                for (c, slot) in values.iter_mut().enumerate().take(count) {
                    let at = (src as usize).wrapping_add(c);
                    *slot = reg_input.get(at).copied().flatten();
                }
                for (c, &value) in values.iter().enumerate().take(count) {
                    let at = (dst as usize).wrapping_add(c);
                    if let Some(entry) = reg_input.get_mut(at) {
                        *entry = value;
                    }
                }
            }
            Op::Sample2D { dst, u, v, .. } => {
                let Some(su) = reg_input.get(u as usize).copied().flatten() else {
                    return;
                };
                let Some(sv) = reg_input.get(v as usize).copied().flatten() else {
                    return;
                };
                match uv {
                    None => uv = Some((su, sv)),
                    Some(prev) if prev != (su, sv) => return,
                    Some(_) => {}
                }
                for c in 0..4u16 {
                    let at = dst.wrapping_add(c) as usize;
                    if let Some(entry) = reg_input.get_mut(at) {
                        *entry = None;
                    }
                }
            }
            Op::SampleCube { .. }
            | Op::Sample2DArray { .. }
            | Op::Sample3D { .. }
            | Op::Sample2DShadow { .. }
            | Op::SampleCubeShadow { .. }
            | Op::Sample2DArrayShadow { .. }
            | Op::DfDx { .. }
            | Op::DfDy { .. }
            | Op::Fwidth { .. }
            | Op::Jump { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::EndIfExit { .. }
            | Op::StoreRegIndexed { .. } => return,
            _ => op.for_each_write(|r| {
                if let Some(entry) = reg_input.get_mut(r as usize) {
                    *entry = None;
                }
            }),
        }
    }
    if let Some((u, v)) = uv {
        let is_flat = |slot: u16| {
            shader.reflection.varyings.iter().any(|desc| {
                desc.flat && slot >= desc.slot_start && slot - desc.slot_start < desc.scalar_count
            })
        };
        if is_flat(u) || is_flat(v) {
            return;
        }
    }
    shader.reflection.vrs_uv_slots = uv;
}

/// Recognizes `texture2D(sampler, uv)` written to all four channels from one `Sample2D`.
pub(super) fn classify_sampled(
    shader: &mut CompiledShader,
    src: &[Option<ScalarSrc>],
    values: [ScalarSrc; 4],
    samples: usize,
) {
    use ScalarSrc::*;
    if samples != 1 {
        return;
    }
    let [Sample {
        sampler,
        u,
        v,
        channel: 0,
    }, Sample {
        sampler: s1,
        u: u1,
        v: v1,
        channel: 1,
    }, Sample {
        sampler: s2,
        u: u2,
        v: v2,
        channel: 2,
    }, Sample {
        sampler: s3,
        u: u3,
        v: v3,
        channel: 3,
    }] = values
    else {
        return;
    };
    if sampler != s1 || sampler != s2 || sampler != s3 {
        return;
    }
    if u != u1 || u != u2 || u != u3 || v != v1 || v != v2 || v != v3 {
        return;
    }
    let (Some(Input(su)), Some(Input(sv))) = (
        src.get(u as usize).copied().flatten(),
        src.get(v as usize).copied().flatten(),
    ) else {
        return;
    };
    if sv == su.wrapping_add(1) {
        shader.reflection.trivial = Some(TrivialFragment::Sampled2D {
            sampler_slot: sampler,
            uv_varying_slot: su,
        });
    }
}

/// The lane mask a comparison yields for two scalar operands, matching `Lane16`'s bit pattern.
#[inline(never)]
pub(super) fn cmp_bits(op: CmpOp, a: f32, b: f32) -> u32 {
    let (a, b) = (Lane4::splat_f32(a), Lane4::splat_f32(b));
    let mask = match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    };
    mask.to_bits()[0]
}

/// One block-local structural fact about a register, stamped with the block epoch and the write
/// versions of its inputs, so a write invalidates it in O(1) without scanning the table.
#[derive(Clone, Copy)]
pub(super) struct RelSlot {
    pub(super) epoch: u32,
    pub(super) value: (u16, u16),
    pub(super) ver_a: u32,
    pub(super) ver_b: u32,
}

impl RelSlot {
    pub(super) const EMPTY: Self = Self {
        epoch: 0,
        value: (0, 0),
        ver_a: 0,
        ver_b: 0,
    };
}

/// Resets a relation table to `len` empty slots through an iterator extend, which lowers to a
/// bulk zero fill instead of v128 stores that V8 spills across its loop stack check.
#[inline]
pub(super) fn reset_rel_slots(slots: &mut Vec<RelSlot>, len: usize) {
    slots.clear();
    slots.extend((0..len).map(|_| RelSlot::EMPTY));
}

/// Grows a relation table to `len` with the same bulk zero fill.
#[inline]
pub(super) fn extend_rel_slots(slots: &mut Vec<RelSlot>, len: usize) {
    let add = len.saturating_sub(slots.len());
    if add != 0 {
        slots.extend((0..add).map(|_| RelSlot::EMPTY));
    }
}
