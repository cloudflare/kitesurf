// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::Op;

use super::util::{index_clamp, rd_lane4, wr_lane4};
use super::{rd, wr, Ctx};

fn write_quad_active(regs: &mut [Lane16], dst: u16, q: usize, active: Lane4, out: [Lane4; 4]) {
    let Some(window) = regs
        .get_mut(usize::from(dst)..)
        .and_then(|r| r.get_mut(..4))
    else {
        return;
    };
    let Ok(window) = <&mut [Lane16; 4]>::try_from(window) else {
        return;
    };
    let q = q & 3;
    window[0].0[q] = Lane4::select(active, out[0], window[0].0[q]);
    window[1].0[q] = Lane4::select(active, out[1], window[1].0[q]);
    window[2].0[q] = Lane4::select(active, out[2], window[2].0[q]);
    window[3].0[q] = Lane4::select(active, out[3], window[3].0[q]);
}

/// Merges a sampled batch into `regs[dst..dst + 4]`, writing only active lanes so inactive
/// lanes keep their earlier values. Out-of-range windows are ignored.
pub(super) fn merge_sampled_window(
    regs: &mut [Lane16],
    dst: usize,
    active: &Lane16,
    out: &[Lane16; 4],
) {
    let Some(window) = regs.get_mut(dst..).and_then(|r| r.get_mut(..4)) else {
        return;
    };
    let Ok(window) = <&mut [Lane16; 4]>::try_from(window) else {
        return;
    };
    for_quads!(q, {
        let mask = active.0[q];
        window[0].0[q] = Lane4::select(mask, out[0].0[q], window[0].0[q]);
        window[1].0[q] = Lane4::select(mask, out[1].0[q], window[1].0[q]);
        window[2].0[q] = Lane4::select(mask, out[2].0[q], window[2].0[q]);
        window[3].0[q] = Lane4::select(mask, out[3].0[q], window[3].0[q]);
    });
}

fn write_batch_ref(regs: &mut [Lane16], dst: u16, active: &Lane16, out: &[Lane16; 4]) {
    merge_sampled_window(regs, usize::from(dst), active, out);
}

#[inline(always)]
fn indexed_offset(base: u16, stride: u8, len: u16, idx: i32) -> usize {
    base as usize + index_clamp(idx, len) * usize::from(stride)
}

#[inline(always)]
fn uniform_indexed(ctx: &Ctx<'_>, base: u16, stride: u8, len: u16, idx: i32) -> f32 {
    let off = indexed_offset(base, stride, len, idx);
    ctx.uniforms.get(off).copied().unwrap_or(0.0)
}

#[inline(always)]
fn reg_indexed(
    regs: &[Lane16],
    base: u16,
    stride: u8,
    len: u16,
    idx: i32,
    q: usize,
    k: usize,
) -> u32 {
    let off = indexed_offset(base, stride, len, idx);
    regs.get(off).map_or(0, |r| r.0[q].to_bits()[k])
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn store_reg_lane(
    regs: &mut [Lane16],
    base: u16,
    stride: u8,
    len: u16,
    idx: i32,
    value: u32,
    mask: u32,
    q: usize,
    k: usize,
) {
    if mask == 0 {
        return;
    }
    let off = indexed_offset(base, stride, len, idx);
    if let Some(reg) = regs.get_mut(off) {
        let mut lanes = reg.0[q].to_bits();
        lanes[k] = value;
        reg.0[q] = Lane4::from_bits(lanes);
    }
}

/// Dynamic uniform/register array access, which gathers per lane and is never hot.
#[cold]
#[inline(never)]
pub(super) fn exec_indexed(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    match op {
        Op::LoadUniformIndexed {
            dst,
            base,
            idx,
            stride,
            len,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_i32s();
                let v = Lane4::from_f32s(
                    uniform_indexed(ctx, base, stride, len, idxs[0]),
                    uniform_indexed(ctx, base, stride, len, idxs[1]),
                    uniform_indexed(ctx, base, stride, len, idxs[2]),
                    uniform_indexed(ctx, base, stride, len, idxs[3]),
                );
                wr_lane4(regs, dst, q, v);
            });
        }
        Op::LoadRegIndexed {
            dst,
            base,
            idx,
            stride,
            len,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_i32s();
                let v = Lane4::from_bits([
                    reg_indexed(regs, base, stride, len, idxs[0], q, 0),
                    reg_indexed(regs, base, stride, len, idxs[1], q, 1),
                    reg_indexed(regs, base, stride, len, idxs[2], q, 2),
                    reg_indexed(regs, base, stride, len, idxs[3], q, 3),
                ]);
                wr_lane4(regs, dst, q, v);
            });
        }
        Op::StoreRegIndexed {
            base,
            idx,
            stride,
            len,
            src,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_i32s();
                let values = rd_lane4(regs, src, q).to_bits();
                let mask = active.0[q].to_bits();
                store_reg_lane(regs, base, stride, len, idxs[0], values[0], mask[0], q, 0);
                store_reg_lane(regs, base, stride, len, idxs[1], values[1], mask[1], q, 1);
                store_reg_lane(regs, base, stride, len, idxs[2], values[2], mask[2], q, 2);
                store_reg_lane(regs, base, stride, len, idxs[3], values[3], mask[3], q, 3);
            });
        }
        _ => {}
    }
}

/// Texture sampling, which crosses the `TextureSampler` contract and never belongs inline.
#[cold]
#[inline(never)]
pub(super) fn exec_sample(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    match op {
        Op::Sample2D { dst, sampler, u, v } => {
            let (dst_i, u_i, v_i) = (usize::from(dst), usize::from(u), usize::from(v));
            let op = SamplerOp::D2(sampler);
            sample_batch(regs, ctx, active, active.mask_all(), op, dst_i, &[u_i, v_i]);
        }
        Op::Sample2DLod {
            dst,
            sampler,
            u,
            v,
            lod,
        } => exec_sample_lod_fast(
            regs,
            ctx,
            active,
            active.mask_all(),
            dst,
            u,
            v,
            sampler,
            lod,
        ),
        Op::TexelFetch2D {
            dst,
            sampler,
            x,
            y,
            lod,
        } => exec_texel_fetch_fast(
            regs,
            ctx,
            active,
            active.mask_all(),
            dst,
            x,
            y,
            sampler,
            lod,
        ),
        Op::TextureSize2D { dst, sampler, lod } => {
            exec_texture_size_2d(regs, ctx, dst, sampler, lod);
        }
        _ => exec_sample_cold(regs, ctx, active, op),
    }
}

/// The sampler batch ops that share the window/direct and temp/merge paths.
#[derive(Clone, Copy)]
pub(super) enum SamplerOp {
    D2(u8),
    Cube(u8),
    CubeLod(u8),
}

/// A sampler input reference, or the shared zero register when it is out of range.
#[inline(always)]
fn or_zero<'a>(v: Option<&'a Lane16>, zero: &'a Lane16) -> &'a Lane16 {
    v.unwrap_or(zero)
}

#[inline(always)]
fn call_sampler(
    op: SamplerOp,
    ctx: &Ctx<'_>,
    active: &Lane16,
    r: &[&Lane16; 4],
    out: &mut [Lane16; 4],
) {
    match op {
        SamplerOp::D2(s) => ctx.samplers.sample_2d_16(s, r[0], r[1], active, out),
        SamplerOp::Cube(s) => ctx
            .samplers
            .sample_cube_16(s, r[0], r[1], r[2], active, out),
        SamplerOp::CubeLod(s) => {
            ctx.samplers
                .sample_cube_lod_16(usize::from(s), r[0], r[1], r[2], r[3], active, out)
        }
    }
}

/// One 16-lane sampler call: direct into the output window when every lane is live and the
/// inputs sit outside it, otherwise a temp whose active lanes merge into `regs`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_batch<const N: usize>(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: SamplerOp,
    dst: usize,
    inputs: &[usize; N],
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let zero = Lane16::zero();
    if all_active {
        if let Some(w) = sample_window(regs, dst, inputs) {
            let mut r = [&zero; 4];
            for (slot, &i) in r.iter_mut().zip(inputs) {
                *slot = or_zero(w.input(i), &zero);
            }
            call_sampler(op, ctx, active, &r, w.out);
            return;
        }
    }
    let mut r = [&zero; 4];
    for (slot, &i) in r.iter_mut().zip(inputs) {
        *slot = or_zero(regs.get(i), &zero);
    }
    let mut out = [Lane16::zero(); 4];
    call_sampler(op, ctx, active, &r, &mut out);
    merge_sampled_window(regs, dst, active, &out);
}

/// `TextureSize2D`: one sampler query per lane LOD, splat when every lane shares lane 0's.
#[inline(never)]
pub(super) fn exec_texture_size_2d(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    dst: u16,
    sampler: u8,
    lod: u16,
) {
    let lod_vals = regs
        .get(usize::from(lod))
        .map_or([0i32; 16], |r| r.to_i32_array());
    let first = lod_vals[0];
    let (w, h) = ctx.samplers.texture_size_2d(sampler, first);
    if lod_vals.iter().all(|&v| v == first) {
        wr(regs, dst, Lane16::splat_i32(w as i32));
        wr(regs, dst.wrapping_add(1), Lane16::splat_i32(h as i32));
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
    wr(regs, dst, to_lane(ws));
    wr(regs, dst.wrapping_add(1), to_lane(hs));
}

/// Cold texture forms (cube, array, 3D and shadow): one shared output array and borrowed
/// coordinate registers, outlined so the 2D path keeps a small frame.
#[cold]
#[inline(never)]
fn exec_sample_cold(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    let zero = Lane16::zero();
    let mut out = [Lane16::zero(); 4];
    match op {
        Op::SampleCube {
            dst,
            sampler,
            x,
            y,
            z,
        } => {
            let inputs = [usize::from(x), usize::from(y), usize::from(z)];
            let op = SamplerOp::Cube(sampler);
            sample_batch(
                regs,
                ctx,
                active,
                active.mask_all(),
                op,
                usize::from(dst),
                &inputs,
            );
        }
        Op::SampleCubeLod {
            dst,
            sampler,
            dir,
            lod,
        } => {
            let inputs = [
                usize::from(dir),
                usize::from(dir.wrapping_add(1)),
                usize::from(dir.wrapping_add(2)),
                usize::from(lod),
            ];
            let op = SamplerOp::CubeLod(sampler);
            sample_batch(
                regs,
                ctx,
                active,
                active.mask_all(),
                op,
                usize::from(dst),
                &inputs,
            );
        }
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let rz = regs.get(usize::from(ref_z)).unwrap_or(&zero);
            let value = ctx
                .samplers
                .sample_2d_shadow_16(sampler as usize, uv, vv, rz, active);
            let old = rd(regs, dst);
            wr(regs, dst, Lane16::select(*active, value, old));
        }
        Op::SampleCubeShadow {
            dst,
            sampler,
            dir,
            ref_z,
        } => {
            let xv = regs.get(usize::from(dir)).unwrap_or(&zero);
            let yv = regs.get(usize::from(dir.wrapping_add(1))).unwrap_or(&zero);
            let zv = regs.get(usize::from(dir.wrapping_add(2))).unwrap_or(&zero);
            let rz = regs.get(usize::from(ref_z)).unwrap_or(&zero);
            let value =
                ctx.samplers
                    .sample_cube_shadow_16(sampler as usize, xv, yv, zv, rz, active);
            let old = rd(regs, dst);
            wr(regs, dst, Lane16::select(*active, value, old));
        }
        Op::Sample2DArrayShadow {
            dst,
            sampler,
            uvl,
            ref_z,
        } => {
            let uv = regs.get(usize::from(uvl)).unwrap_or(&zero);
            let vv = regs.get(usize::from(uvl.wrapping_add(1))).unwrap_or(&zero);
            let lv = regs.get(usize::from(uvl.wrapping_add(2))).unwrap_or(&zero);
            let rz = regs.get(usize::from(ref_z)).unwrap_or(&zero);
            let value =
                ctx.samplers
                    .sample_2d_array_shadow_16(sampler as usize, uv, vv, lv, rz, active);
            let old = rd(regs, dst);
            wr(regs, dst, Lane16::select(*active, value, old));
        }
        Op::Sample2DArray {
            dst,
            sampler,
            u,
            v,
            layer,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let lv = regs.get(usize::from(layer)).unwrap_or(&zero);
            ctx.samplers
                .sample_2d_array_16(sampler as usize, uv, vv, lv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample2DArrayLod {
            dst,
            sampler,
            uvl,
            lod,
        } => {
            let uv = regs.get(usize::from(uvl)).unwrap_or(&zero);
            let vv = regs.get(usize::from(uvl.wrapping_add(1))).unwrap_or(&zero);
            let lv = regs.get(usize::from(uvl.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers.sample_2d_array_lod_16(
                sampler as usize,
                uv,
                vv,
                lv,
                lod_v,
                active,
                &mut out,
            );
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample3D {
            dst,
            sampler,
            u,
            v,
            w,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let wv = regs.get(usize::from(w)).unwrap_or(&zero);
            ctx.samplers
                .sample_3d_16(sampler as usize, uv, vv, wv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample3DLod {
            dst,
            sampler,
            uvw,
            lod,
        } => {
            let uv = regs.get(usize::from(uvw)).unwrap_or(&zero);
            let vv = regs.get(usize::from(uvw.wrapping_add(1))).unwrap_or(&zero);
            let wv = regs.get(usize::from(uvw.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers
                .sample_3d_lod_16(sampler as usize, uv, vv, wv, lod_v, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TexelFetch2DArray {
            dst,
            sampler,
            xyl,
            lod,
        } => {
            let xv = regs.get(usize::from(xyl)).unwrap_or(&zero);
            let yv = regs.get(usize::from(xyl.wrapping_add(1))).unwrap_or(&zero);
            let lv = regs.get(usize::from(xyl.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers.texel_fetch_2d_array_16(
                sampler as usize,
                xv,
                yv,
                lv,
                lod_v,
                active,
                &mut out,
            );
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TexelFetch3D {
            dst,
            sampler,
            xyz,
            lod,
        } => {
            let xv = regs.get(usize::from(xyz)).unwrap_or(&zero);
            let yv = regs.get(usize::from(xyz.wrapping_add(1))).unwrap_or(&zero);
            let zv = regs.get(usize::from(xyz.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers
                .texel_fetch_3d_16(sampler as usize, xv, yv, zv, lod_v, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TextureSize3D { dst, sampler, lod } => {
            let lod_vals = regs
                .get(usize::from(lod))
                .map_or([0i32; 16], |r| r.to_i32_array());
            let first = lod_vals[0];
            let (w, h, d) = ctx.samplers.texture_size_3d(sampler as usize, first);
            if lod_vals.iter().all(|&v| v == first) {
                wr(regs, dst, Lane16::splat_i32(w as i32));
                wr(regs, dst.wrapping_add(1), Lane16::splat_i32(h as i32));
                wr(regs, dst.wrapping_add(2), Lane16::splat_i32(d as i32));
                return;
            }
            let mut ws = [0u32; 16];
            let mut hs = [0u32; 16];
            let mut ds = [0u32; 16];
            for (i, &level) in lod_vals.iter().enumerate() {
                let (wi, hi, di) = if level == first {
                    (w, h, d)
                } else {
                    ctx.samplers.texture_size_3d(sampler as usize, level)
                };
                ws[i] = wi;
                hs[i] = hi;
                ds[i] = di;
            }
            let to_lane = |xs: [u32; 16]| Lane16::from_array(xs.map(f32::from_bits));
            wr(regs, dst, to_lane(ws));
            wr(regs, dst.wrapping_add(1), to_lane(hs));
            wr(regs, dst.wrapping_add(2), to_lane(ds));
        }
        _ => {}
    }
}

/// A mutable four-register destination window plus the registers before and after it, so
/// sampler inputs can be borrowed from either side without aliasing the window.
struct SampleWindow<'a> {
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    end: usize,
    out: &'a mut [Lane16; 4],
}

impl<'a> SampleWindow<'a> {
    /// A sampler input register; `None` when it is out of range.
    #[inline(always)]
    fn input(&self, i: usize) -> Option<&'a Lane16> {
        if i < self.dst {
            self.head.get(i)
        } else {
            self.tail.get(i - self.end)
        }
    }
}

/// Splits `regs` at `dst`; `None` when the window leaves `regs` or an input overlaps it.
#[inline]
fn sample_window<'a, const N: usize>(
    regs: &'a mut [Lane16],
    dst: usize,
    inputs: &[usize; N],
) -> Option<SampleWindow<'a>> {
    let end = dst.checked_add(4)?;
    if end > regs.len() || inputs.iter().any(|&i| (dst..end).contains(&i)) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    Some(SampleWindow {
        head,
        tail,
        dst,
        end,
        out,
    })
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_lod_quad(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u16,
    u: u16,
    v: u16,
    lod: u16,
    sampler: u8,
    q: usize,
) {
    let q = q & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let uq = regs.get(usize::from(u)).map_or(Lane4::zero(), |r| r.0[q]);
    let vq = regs.get(usize::from(v)).map_or(Lane4::zero(), |r| r.0[q]);
    let lq = regs.get(usize::from(lod)).map_or(Lane4::zero(), |r| r.0[q]);
    let out = ctx.samplers.sample_2d_lod(sampler, uq, vq, lq);
    write_quad_active(regs, dst, q, active.0[q], out);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn texel_fetch_quad(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u16,
    x: u16,
    y: u16,
    lod: u16,
    sampler: u8,
    q: usize,
) {
    let q = q & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let xq = regs.get(usize::from(x)).map_or(Lane4::zero(), |r| r.0[q]);
    let yq = regs.get(usize::from(y)).map_or(Lane4::zero(), |r| r.0[q]);
    let lq = regs.get(usize::from(lod)).map_or(Lane4::zero(), |r| r.0[q]);
    let out = ctx.samplers.texel_fetch_2d(sampler, xq, yq, lq);
    write_quad_active(regs, dst, q, active.0[q], out);
}

/// Samples `Sample2DLod` straight into `regs[dst..dst + 4]` when the inputs sit outside that
/// window and every lane is live; a partial batch merges through a temp, writing only active
/// lanes so inactive lanes keep their earlier values. Both interpreters call this, so
/// `wasm-opt -O3` cannot fold it into either dispatch loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_sample_lod_fast(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u16,
    u: u16,
    v: u16,
    sampler: u8,
    lod: u16,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, u_i, v_i, lod_i) = (
        usize::from(dst),
        usize::from(u),
        usize::from(v),
        usize::from(lod),
    );
    if all_active {
        if let Some(w) = sample_window(regs, dst_i, &[u_i, v_i, lod_i]) {
            let zero = Lane16::zero();
            let (ur, vr) = (or_zero(w.input(u_i), &zero), or_zero(w.input(v_i), &zero));
            let lr = or_zero(w.input(lod_i), &zero);
            ctx.samplers
                .sample_2d_lod_16(sampler, ur, vr, lr, active, w.out);
            return;
        }
    }
    let mut tmp = [Lane16::zero(); 4];
    if let (Some(u_ref), Some(v_ref), Some(lod_ref)) =
        (regs.get(u_i), regs.get(v_i), regs.get(lod_i))
    {
        ctx.samplers
            .sample_2d_lod_16(sampler, u_ref, v_ref, lod_ref, active, &mut tmp);
        merge_sampled_window(regs, dst_i, active, &tmp);
    } else {
        for_quads!(q, {
            sample_lod_quad(regs, ctx, active, dst, u, v, lod, sampler, q);
        });
    }
}

/// Fetches `TexelFetch2D` straight into `regs[dst..dst + 4]` under the same window rule and
/// active-lane merge as `exec_sample_lod_fast`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_texel_fetch_fast(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u16,
    x: u16,
    y: u16,
    sampler: u8,
    lod: u16,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, x_i, y_i, lod_i) = (
        usize::from(dst),
        usize::from(x),
        usize::from(y),
        usize::from(lod),
    );
    if all_active {
        if let Some(w) = sample_window(regs, dst_i, &[x_i, y_i, lod_i]) {
            let zero = Lane16::zero();
            let (xr, yr) = (or_zero(w.input(x_i), &zero), or_zero(w.input(y_i), &zero));
            let lr = or_zero(w.input(lod_i), &zero);
            ctx.samplers
                .texel_fetch_2d_16(sampler, xr, yr, lr, active, w.out);
            return;
        }
    }
    let mut tmp = [Lane16::zero(); 4];
    if let (Some(x_ref), Some(y_ref), Some(lod_ref)) =
        (regs.get(x_i), regs.get(y_i), regs.get(lod_i))
    {
        ctx.samplers
            .texel_fetch_2d_16(sampler, x_ref, y_ref, lod_ref, active, &mut tmp);
        merge_sampled_window(regs, dst_i, active, &tmp);
    } else {
        for_quads!(q, {
            texel_fetch_quad(regs, ctx, active, dst, x, y, lod, sampler, q);
        });
    }
}
