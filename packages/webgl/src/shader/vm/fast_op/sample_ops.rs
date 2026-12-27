// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::sample::{exec_texture_size_2d, sample_batch, SamplerOp};
use super::super::{
    exec_sample, exec_sample_lod_fast, exec_texel_fetch_fast, index_clamp, Ctx, FastRegs,
    LaneMasks, Outs, RegFile, FAST_REG_CAP,
};
use super::dispatch::{exec_return_vec4_slow, ExitState};
use super::{FastOp, Tag};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{FastShadowUnit, Op};

/// `Sample2D` direct path: forwards to the shared batch sampler with the fixed file's bounds.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_sample_2d_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u8,
    u: u8,
    v: u8,
    sampler: u8,
) {
    let (dst_i, u_i, v_i) = (usize::from(dst), usize::from(u), usize::from(v));
    let kind = SamplerOp::D2(sampler);
    sample_batch(
        &mut regs[..],
        ctx,
        active,
        all_active,
        kind,
        dst_i,
        &[u_i, v_i],
    );
}

/// A uniform index register when every lane's raw `i32` word equals lane 0's.
#[inline(always)]
fn uniform_index(idx: Lane16) -> Option<i32> {
    let i0 = idx.0[0].to_i32s()[0];
    let s = Lane4::splat_i32(i0);
    let same = idx.0[0]
        .i32_eq(s)
        .and(idx.0[1].i32_eq(s))
        .and(idx.0[2].i32_eq(s))
        .and(idx.0[3].i32_eq(s));
    same.mask_all().then_some(i0)
}

/// Reads one fixed-file register, zero past the file, matching the wide slice's read.
#[inline(always)]
fn reg_at(regs: &[Lane16], i: usize) -> Lane16 {
    match regs.get(i) {
        Some(r) => *r,
        None => Lane16::zero(),
    }
}

/// `LoadUniformIndexed` with a uniform-index fast path; divergent indices gather per lane.
#[inline(never)]
pub(super) fn exec_load_uniform_indexed(
    regs: &mut [Lane16; FAST_REG_CAP],
    uniforms: &[f32],
    dst: u8,
    index: u8,
    base: u16,
    stride: u8,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let len = u16::from(count);
    let idx = regs.rd(u16::from(index));
    if let Some(i0) = uniform_index(idx) {
        let k = index_clamp(i0, len);
        let off = usize::from(base) + k * usize::from(stride);
        let val = uniforms.get(off).copied().unwrap_or(0.0);
        regs.wr(u16::from(dst), Lane16::splat_f32(val));
        return;
    }
    let idxs = idx.to_i32_array();
    let mut out = [0.0f32; 16];
    for (l, &lane) in idxs.iter().enumerate() {
        let k = index_clamp(lane, len);
        out[l] = uniforms
            .get(usize::from(base) + k * usize::from(stride))
            .copied()
            .unwrap_or(0.0);
    }
    regs.wr(u16::from(dst), Lane16::from_array(out));
}

/// `LoadRegIndexed` with the same uniform-index fast path over the fixed register file.
#[inline(never)]
pub(super) fn exec_load_reg_indexed(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: u8,
    index: u8,
    base: u16,
    stride: u8,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let len = u16::from(count);
    let idx = regs.rd(u16::from(index));
    if let Some(i0) = uniform_index(idx) {
        let k = index_clamp(i0, len);
        let off = usize::from(base) + k * usize::from(stride);
        let val = reg_at(&*regs.0, off);
        regs.wr(u16::from(dst), val);
        return;
    }
    let idxs = idx.to_i32_array();
    let mut out = [0u32; 16];
    for (l, &lane) in idxs.iter().enumerate() {
        let k = index_clamp(lane, len);
        let off = usize::from(base) + k * usize::from(stride);
        out[l] = regs.0.get(off).map_or(0, |r| r.0[l / 4].to_bits()[l % 4]);
    }
    regs.wr(u16::from(dst), Lane16::from_array(out.map(f32::from_bits)));
}

/// Copies `count` contiguous inputs into `dst..`; one call per packed load keeps the dispatch
/// loop small. The whole-window slice checks the input table once; a short table falls back to
/// the per-lane path so missing lanes splat zero like `Tag::LoadInput`.
#[inline(never)]
pub(super) fn exec_vec_load(
    regs: &mut [Lane16; FAST_REG_CAP],
    inputs: &[Lane16],
    dst: u16,
    slot: usize,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let count = usize::from(count);
    if let Some(src) = inputs.get(slot..slot + count) {
        for (k, v) in src.iter().enumerate() {
            regs.wr(dst + k as u16, *v);
        }
        return;
    }
    for k in 0..count {
        let v = match inputs.get(slot + k) {
            Some(v) => *v,
            None => Lane16::zero(),
        };
        regs.wr(dst + k as u16, v);
    }
}

/// `LoadInput` followed by `StoreOutput` of that register: the loaded value goes straight to the
/// output slot while the register write stays observable.
#[inline(never)]
pub(super) fn exec_load_input_store_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let value = match ctx.inputs.get(usize::from(op.imm())) {
        Some(v) => *v,
        None => Lane16::zero(),
    };
    regs[usize::from(op.a())] = value;
    let slot = usize::from(op.b());
    if ctx.fragment {
        if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
            if all_active {
                out[slot % 4] = value;
            } else {
                let old = out[slot % 4];
                out[slot % 4] = Lane16::select(*active, value, old);
            }
        }
    } else if let Some(out) = outs.vert.as_mut().and_then(|out| out.get_mut(slot)) {
        *out = value;
    }
}

/// `VecLoadInput` and a `ReturnVec4` of its window, optionally with an intervening
/// `LoadInputStoreOutput` of a disjoint register: the returned lanes come straight from the
/// loaded inputs instead of round-tripping through the register file.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_vec_load_return_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if op.imm() & 1 != 0 {
        let mid = FastOp::new(
            Tag::LoadInputStoreOutput,
            op.c(),
            op.d(),
            0,
            0,
            0,
            u16::from(op.e()),
        );
        exec_load_input_store_fast(regs, ctx, outs, &masks.active, all_active, mid);
    }
    let dst = op.ra();
    let slot = usize::from(op.b());
    let full_return = ctx.fragment && (all_active || (sp == 0 && all_alive));
    if full_return {
        if let Some(out) = outs.frag.as_mut().and_then(|out| out.first_mut()) {
            let active = masks.active;
            for c in 0..4 {
                let v = ctx
                    .inputs
                    .get(slot + c)
                    .copied()
                    .unwrap_or_else(Lane16::zero);
                regs[usize::from((dst + c as u16) as u8)] = v;
                out[c] = if all_active {
                    v
                } else {
                    Lane16::select(active, v, out[c])
                };
            }
            return ExitState {
                all_alive,
                all_active,
                stop: true,
            };
        }
        exec_vec_load(regs, ctx.inputs, dst, slot, 4);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    exec_vec_load(regs, ctx.inputs, dst, slot, 4);
    let ret = FastOp::new(Tag::ReturnVec4, op.a(), 0, 0, 0, 0, 0);
    exec_return_vec4_slow(regs, ctx, outs, masks, ret, sp, all_alive, all_active)
}

/// Writes `count` contiguous registers to their output slots with the scalar `StoreOutput` lane
/// masking: a fragment store keeps an inactive lane's earlier value, a vertex store replaces it.
#[inline(never)]
pub(super) fn exec_vec_store(
    regs: &[Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let fragment = ctx.fragment;
    let src = op.ra();
    let slot = usize::from(op.imm());
    let count = op.b();
    for k in 0..count {
        let value = regs[usize::from((src + u16::from(k)) as u8)];
        if fragment {
            let s = slot + usize::from(k);
            if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(s / 4)) {
                if all_active {
                    out[s % 4] = value;
                } else {
                    let old = out[s % 4];
                    out[s % 4] = Lane16::select(*active, value, old);
                }
            }
        } else if let Some(out) = outs
            .vert
            .as_mut()
            .and_then(|out| out.get_mut(slot + usize::from(k)))
        {
            *out = value;
        }
    }
}

/// Writes a zero register for a missing builtin/input slot; outlined so `run` carries no zero
/// `v128.const` across its loop (which V8 would spill to the stack).
#[inline(never)]
pub(super) fn exec_zero_fast(regs: &mut [Lane16; FAST_REG_CAP], dst: u8) {
    let mut regs = FastRegs(regs);
    regs.wr(u16::from(dst), Lane16::zero());
}

/// `Sample2DLod`, `TexelFetch2D`, `SampleCube`, `SampleCubeLod` and `TextureSize2D`: direct
/// sampler calls without the cold `Tag::Sample` escape.
#[inline(never)]
pub(super) fn exec_sampler_other_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    match op.tag() {
        Tag::Sample2DLod => exec_sample_lod_fast(
            &mut regs[..],
            ctx,
            active,
            all_active,
            op.ra(),
            op.rb(),
            op.rc(),
            op.d(),
            op.re(),
        ),
        Tag::TexelFetch2D => exec_texel_fetch_fast(
            &mut regs[..],
            ctx,
            active,
            all_active,
            op.ra(),
            op.rb(),
            op.rc(),
            op.d(),
            op.re(),
        ),
        Tag::SampleCube => {
            let inputs = [
                usize::from(op.b()),
                usize::from(op.c()),
                usize::from(op.d()),
            ];
            let all = all_active && active.mask_all();
            let kind = SamplerOp::Cube(op.e());
            sample_batch(
                &mut regs[..],
                ctx,
                active,
                all,
                kind,
                usize::from(op.a()),
                &inputs,
            );
        }
        Tag::SampleCubeLod => {
            let dir = usize::from(op.b());
            let inputs = [
                dir,
                dir.wrapping_add(1),
                dir.wrapping_add(2),
                usize::from(op.c()),
            ];
            let kind = SamplerOp::CubeLod(op.d());
            let all = active.mask_all();
            sample_batch(
                &mut regs[..],
                ctx,
                active,
                all,
                kind,
                usize::from(op.a()),
                &inputs,
            );
        }
        Tag::TextureSize2D => {
            let (dst, lod) = (u16::from(op.a()), u16::from(op.c()));
            exec_texture_size_2d(&mut regs[..], ctx, dst, op.b(), lod);
        }
        _ => {}
    }
}

/// The cold `Tag::Sample` escape that re-reads its wide op from `slow_ops`.
#[inline(never)]
pub(super) fn exec_sample_escape_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    slow_ops: &[Op],
    index: usize,
) {
    if let Some(&original) = slow_ops.get(index) {
        exec_sample(&mut regs[..], ctx, active, original);
    }
}

/// `Sample2DShadow` direct path with a one-slot unit cache: consecutive taps on the same
/// shadow sampler skip resolving the level, wrap, filter and compare on every call.
#[inline(never)]
pub(super) fn exec_sample_2d_shadow_cached<'a>(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'a>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
    last_shadow: &mut Option<(u8, FastShadowUnit<'a>)>,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst, u, v, rz) = (
        usize::from(op.a()),
        usize::from(op.b()),
        usize::from(op.c()),
        usize::from(op.d()),
    );
    let sampler = op.e();
    if let Some((cached, unit)) = last_shadow.as_ref() {
        if *cached == sampler {
            let value = unit.sample_16(&regs[u], &regs[v], &regs[rz], active);
            regs[dst] = if all_active {
                value
            } else {
                Lane16::select(*active, value, regs[dst])
            };
            return;
        }
    }
    let value = if let Some(unit) = ctx.samplers.fast_shadow_unit(sampler) {
        let value = unit.sample_16(&regs[u], &regs[v], &regs[rz], active);
        *last_shadow = Some((sampler, unit));
        value
    } else {
        ctx.samplers.sample_2d_shadow_16(
            usize::from(sampler),
            &regs[u],
            &regs[v],
            &regs[rz],
            active,
        )
    };
    regs[dst] = if all_active {
        value
    } else {
        Lane16::select(*active, value, regs[dst])
    };
}
