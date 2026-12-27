// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{
    exec_sample, exec_sample_lod_fast, exec_texel_fetch_fast, index_clamp, merge_sampled_window,
    Ctx, FastRegs, LaneMasks, Outs, RegFile, FAST_REG_CAP,
};
use super::dispatch::{exec_return_vec4_slow, ExitState};
use super::{FastOp, Tag};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{FastShadowUnit, Op};

/// Splits the register file into the two sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
fn sample_window(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: usize,
    u: usize,
    v: usize,
) -> Option<(&Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    if end > FAST_REG_CAP || (dst..end).contains(&u) || (dst..end).contains(&v) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let u_ref: &Lane16 = if u < dst {
        head.get(u)?
    } else {
        tail.get(u - end)?
    };
    let v_ref: &Lane16 = if v < dst {
        head.get(v)?
    } else {
        tail.get(v - end)?
    };
    Some((u_ref, v_ref, out))
}

/// Splits the register file into three sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
fn sample_window3(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: usize,
    i0: usize,
    i1: usize,
    i2: usize,
) -> Option<(&Lane16, &Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    let overlaps = |i: usize| (dst..end).contains(&i);
    if end > FAST_REG_CAP || overlaps(i0) || overlaps(i1) || overlaps(i2) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let r0: &Lane16 = if i0 < dst {
        head.get(i0)?
    } else {
        tail.get(i0 - end)?
    };
    let r1: &Lane16 = if i1 < dst {
        head.get(i1)?
    } else {
        tail.get(i1 - end)?
    };
    let r2: &Lane16 = if i2 < dst {
        head.get(i2)?
    } else {
        tail.get(i2 - end)?
    };
    Some((r0, r1, r2, out))
}

/// Splits the register file into four sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_window4(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: usize,
    i0: usize,
    i1: usize,
    i2: usize,
    i3: usize,
) -> Option<(&Lane16, &Lane16, &Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    let overlaps = |i: usize| (dst..end).contains(&i);
    if end > FAST_REG_CAP || overlaps(i0) || overlaps(i1) || overlaps(i2) || overlaps(i3) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let r0: &Lane16 = if i0 < dst {
        head.get(i0)?
    } else {
        tail.get(i0 - end)?
    };
    let r1: &Lane16 = if i1 < dst {
        head.get(i1)?
    } else {
        tail.get(i1 - end)?
    };
    let r2: &Lane16 = if i2 < dst {
        head.get(i2)?
    } else {
        tail.get(i2 - end)?
    };
    let r3: &Lane16 = if i3 < dst {
        head.get(i3)?
    } else {
        tail.get(i3 - end)?
    };
    Some((r0, r1, r2, r3, out))
}

/// Samples `Tag::Sample2D` straight into `regs[dst..dst + 4]` when the inputs sit outside that
/// window and every lane is live. A partial batch, an overlapping input or a dead quad merges
/// through a temp, writing only active lanes so inactive lanes keep their earlier values.
#[inline(never)]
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
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, u_i, v_i) = (usize::from(dst), usize::from(u), usize::from(v));
    if all_active {
        if let Some((u_ref, v_ref, out)) = sample_window(regs, dst_i, u_i, v_i) {
            ctx.samplers
                .sample_2d_16(sampler, u_ref, v_ref, active, out);
            return;
        }
    }
    let mut out = [Lane16::zero(); 4];
    if let (Some(u_ref), Some(v_ref)) = (regs.get(u_i), regs.get(v_i)) {
        ctx.samplers
            .sample_2d_16(sampler, u_ref, v_ref, active, &mut out);
    } else {
        let (uv, vv) = (reg_at(&regs[..], u_i), reg_at(&regs[..], v_i));
        ctx.samplers
            .sample_2d_16(sampler, &uv, &vv, active, &mut out);
    }
    merge_sampled_window(&mut regs[..], dst_i, active, &out);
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

/// `SampleCube` direct path: one `sample_cube_16` call straight into the output window when
/// every lane is live and the direction inputs do not overlap it; a partial batch merges
/// through a temp so inactive lanes keep their earlier values.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u8,
    x: u8,
    y: u8,
    z: u8,
    sampler: u8,
) {
    let all_active = all_active && active.mask_all();
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, x_i, y_i, z_i) = (
        usize::from(dst),
        usize::from(x),
        usize::from(y),
        usize::from(z),
    );
    if all_active {
        if let Some((x_ref, y_ref, z_ref, out)) = sample_window3(regs, dst_i, x_i, y_i, z_i) {
            ctx.samplers
                .sample_cube_16(sampler, x_ref, y_ref, z_ref, active, out);
            return;
        }
    }
    let mut out = [Lane16::zero(); 4];
    if let (Some(x_ref), Some(y_ref), Some(z_ref)) = (regs.get(x_i), regs.get(y_i), regs.get(z_i)) {
        ctx.samplers
            .sample_cube_16(sampler, x_ref, y_ref, z_ref, active, &mut out);
    } else {
        let xv = reg_at(&regs[..], x_i);
        let yv = reg_at(&regs[..], y_i);
        let zv = reg_at(&regs[..], z_i);
        ctx.samplers
            .sample_cube_16(sampler, &xv, &yv, &zv, active, &mut out);
    }
    merge_sampled_window(&mut regs[..], dst_i, active, &out);
}

/// `SampleCubeLod` direct path: one `sample_cube_lod_16` call straight into the output window
/// when every lane is live and the direction/lod inputs do not overlap it; a partial batch
/// merges through a temp so inactive lanes keep their earlier values.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_lod_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u8,
    dir: u8,
    lod: u8,
    sampler: u8,
) {
    let all_active = active.mask_all();
    if !all_active && !active.mask_any() {
        return;
    }
    let dst_i = usize::from(dst);
    let dir_i = usize::from(dir);
    let (x_i, y_i, z_i) = (dir_i, dir_i.wrapping_add(1), dir_i.wrapping_add(2));
    let lod_i = usize::from(lod);
    if all_active {
        if let Some((x, y, z, lv, out)) = sample_window4(regs, dst_i, x_i, y_i, z_i, lod_i) {
            ctx.samplers
                .sample_cube_lod_16(usize::from(sampler), x, y, z, lv, active, out);
            return;
        }
    }
    let mut out = [Lane16::zero(); 4];
    if let (Some(x), Some(y), Some(z), Some(lv)) =
        (regs.get(x_i), regs.get(y_i), regs.get(z_i), regs.get(lod_i))
    {
        ctx.samplers
            .sample_cube_lod_16(usize::from(sampler), x, y, z, lv, active, &mut out);
    } else {
        let x = reg_at(&regs[..], x_i);
        let y = reg_at(&regs[..], y_i);
        let z = reg_at(&regs[..], z_i);
        let lv = reg_at(&regs[..], lod_i);
        ctx.samplers
            .sample_cube_lod_16(usize::from(sampler), &x, &y, &z, &lv, active, &mut out);
    }
    merge_sampled_window(&mut regs[..], dst_i, active, &out);
}

/// `TextureSize2D` direct path, per lane when the LOD differs across the batch.
#[inline(never)]
pub(super) fn texture_size_2d_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    dst: u8,
    sampler: u8,
    lod: u8,
) {
    let lod_vals = regs[usize::from(lod)].to_i32_array();
    let first = lod_vals[0];
    let (w, h) = ctx.samplers.texture_size_2d(sampler, first);
    let dst_i = usize::from(dst);
    if lod_vals.iter().all(|&v| v == first) {
        regs[dst_i] = Lane16::splat_i32(w as i32);
        regs[dst_i + 1] = Lane16::splat_i32(h as i32);
        return;
    }
    let mut ws = [0.0f32; 16];
    let mut hs = [0.0f32; 16];
    for (i, &level) in lod_vals.iter().enumerate() {
        let (wi, hi) = if level == first {
            (w, h)
        } else {
            ctx.samplers.texture_size_2d(sampler, level)
        };
        ws[i] = wi;
        hs[i] = hi;
    }
    let to_lane = |xs: [f32; 16]| Lane16::from_array(xs.map(|x| f32::from_bits((x as i32) as u32)));
    regs[dst_i] = to_lane(ws);
    regs[dst_i + 1] = to_lane(hs);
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
            sample_cube_fast(
                regs,
                ctx,
                active,
                all_active,
                op.a(),
                op.b(),
                op.c(),
                op.d(),
                op.e(),
            );
        }
        Tag::SampleCubeLod => {
            sample_cube_lod_fast(regs, ctx, active, op.a(), op.b(), op.c(), op.d());
        }
        Tag::TextureSize2D => {
            texture_size_2d_fast(regs, ctx, op.a(), op.b(), op.c());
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

/// `Sample2DShadow` direct path: one sampler call merged into `dst` for the active lanes,
/// matching the cold escape's active-mask handling without the wide-op indirection.
#[inline(never)]
pub(super) fn exec_sample_2d_shadow_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let mut last_shadow = None;
    exec_sample_2d_shadow_cached(regs, ctx, active, all_active, op, &mut last_shadow);
}
