// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::Op;

use super::util::{index_clamp, rd_lane4, wr_lane4};
use super::{rd, wr, Ctx};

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
        for (slot, value) in window.iter_mut().zip(out) {
            slot.0[q] = Lane4::select(mask, value.0[q], slot.0[q]);
        }
    });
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
                let bits = core::array::from_fn(|k| {
                    uniform_indexed(ctx, base, stride, len, idxs[k]).to_bits()
                });
                wr_lane4(regs, dst, q, Lane4::from_bits(bits));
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
                let bits =
                    core::array::from_fn(|k| reg_indexed(regs, base, stride, len, idxs[k], q, k));
                wr_lane4(regs, dst, q, Lane4::from_bits(bits));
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
                for k in 0..4 {
                    let (i, v, m) = (idxs[k], values[k], mask[k]);
                    store_reg_lane(regs, base, stride, len, i, v, m, q, k);
                }
            });
        }
        _ => {}
    }
}

/// Texture sampling, which crosses the `TextureSampler` contract and never belongs inline.
#[cold]
#[inline(never)]
pub(super) fn exec_sample(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    if let Some((sop, dst, coords, n)) = batch_op(op) {
        let dst_i = usize::from(dst);
        sample_batch(
            regs,
            ctx,
            active,
            active.mask_all(),
            sop,
            dst_i,
            &coords[..n],
        );
        return;
    }
    if let Op::TextureSize2D { dst, sampler, lod } = op {
        exec_texture_size_2d(regs, ctx, dst, sampler, lod);
        return;
    }
    exec_sample_cold(regs, ctx, active, op);
}

/// The sampler batch ops that share the window/direct and temp/merge paths. The 2D, 2D-LOD,
/// texel-fetch, cube and cube-LOD forms are also built by the fast path.
#[derive(Clone, Copy)]
pub(super) enum SamplerOp {
    D2(u8),
    Lod2D(u8),
    Fetch2D(u8),
    Cube(u8),
    CubeLod(u8),
    Array(u8),
    ArrayLod(u8),
    D3(u8),
    D3Lod(u8),
    FetchArray(u8),
    Fetch3D(u8),
}

/// A sampler input reference, or the shared zero register when it is out of range.
#[inline(always)]
fn or_zero<'a>(v: Option<&'a Lane16>, zero: &'a Lane16) -> &'a Lane16 {
    v.unwrap_or(zero)
}

/// One 16-lane sampler call over the borrowed inputs `r`.
#[inline(always)]
fn call_sampler(
    op: SamplerOp,
    ctx: &Ctx<'_>,
    active: &Lane16,
    r: &[&Lane16; 4],
    out: &mut [Lane16; 4],
) {
    let s = ctx.samplers;
    match op {
        SamplerOp::D2(i) => s.sample_2d_16(i, r[0], r[1], active, out),
        SamplerOp::Lod2D(i) => s.sample_2d_lod_16(i, r[0], r[1], r[2], active, out),
        SamplerOp::Fetch2D(i) => s.texel_fetch_2d_16(i, r[0], r[1], r[2], active, out),
        SamplerOp::Cube(i) => s.sample_cube_16(i, r[0], r[1], r[2], active, out),
        SamplerOp::CubeLod(i) => {
            s.sample_cube_lod_16(usize::from(i), r[0], r[1], r[2], r[3], active, out)
        }
        SamplerOp::Array(i) => s.sample_2d_array_16(usize::from(i), r[0], r[1], r[2], active, out),
        SamplerOp::ArrayLod(i) => {
            s.sample_2d_array_lod_16(usize::from(i), r[0], r[1], r[2], r[3], active, out)
        }
        SamplerOp::D3(i) => s.sample_3d_16(usize::from(i), r[0], r[1], r[2], active, out),
        SamplerOp::D3Lod(i) => {
            s.sample_3d_lod_16(usize::from(i), r[0], r[1], r[2], r[3], active, out)
        }
        SamplerOp::FetchArray(i) => {
            s.texel_fetch_2d_array_16(usize::from(i), r[0], r[1], r[2], r[3], active, out)
        }
        SamplerOp::Fetch3D(i) => {
            s.texel_fetch_3d_16(usize::from(i), r[0], r[1], r[2], r[3], active, out)
        }
    }
}

/// One 16-lane sampler call: direct into the output window when every lane is live and the
/// inputs sit outside it, otherwise a temp whose active lanes merge into `regs`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_batch(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: SamplerOp,
    dst: usize,
    inputs: &[usize],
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

/// The 16 lane LOD values of register `lod`, zero past the register file.
#[inline(always)]
fn lod_values(regs: &[Lane16], lod: u16) -> [i32; 16] {
    regs.get(usize::from(lod))
        .map_or([0i32; 16], |r| r.to_i32_array())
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
    let lod_vals = lod_values(regs, lod);
    let first = lod_vals[0];
    let (w, h) = ctx.samplers.texture_size_2d(sampler, first);
    if lod_vals.iter().all(|&v| v == first) {
        wr(regs, dst, Lane16::splat_i32(w as i32));
        wr(regs, dst.wrapping_add(1), Lane16::splat_i32(h as i32));
        return;
    }
    let mut sizes = [[0u32; 16]; 2];
    for (i, &level) in lod_vals.iter().enumerate() {
        let (wi, hi) = if level == first {
            (w, h)
        } else {
            ctx.samplers.texture_size_2d(sampler, level)
        };
        sizes[0][i] = wi as i32 as u32;
        sizes[1][i] = hi as i32 as u32;
    }
    for (k, xs) in sizes.into_iter().enumerate() {
        let lane = Lane16::from_array(xs.map(f32::from_bits));
        wr(regs, dst.wrapping_add(k as u16), lane);
    }
}

/// Three coordinate registers `(a, b, c)` and an unused fourth slot.
#[inline(always)]
fn v3(a: u16, b: u16, c: u16) -> [usize; 4] {
    [usize::from(a), usize::from(b), usize::from(c), 0]
}

/// Four coordinate registers: the contiguous vec3 at `base` plus `extra`.
#[inline(always)]
fn v3x(base: u16, extra: u16) -> [usize; 4] {
    [
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
        usize::from(extra),
    ]
}

/// Decodes every batch sampler op into the shared `sample_batch` shape: the sampler op, the
/// destination register, its coordinate registers and how many of them it reads.
#[rustfmt::skip]
fn batch_op(op: Op) -> Option<(SamplerOp, u16, [usize; 4], usize)> {
    let (sop, dst, coords, n) = match op {
        Op::Sample2D { dst, sampler, u, v } => (SamplerOp::D2(sampler), dst, v3(u, v, 0), 2),
        Op::Sample2DLod { dst, sampler, u, v, lod } =>
            (SamplerOp::Lod2D(sampler), dst, v3(u, v, lod), 3),
        Op::TexelFetch2D { dst, sampler, x, y, lod } =>
            (SamplerOp::Fetch2D(sampler), dst, v3(x, y, lod), 3),
        Op::SampleCube { dst, sampler, x, y, z } => (SamplerOp::Cube(sampler), dst, v3(x, y, z), 3),
        Op::SampleCubeLod { dst, sampler, dir, lod } =>
            (SamplerOp::CubeLod(sampler), dst, v3x(dir, lod), 4),
        Op::Sample2DArray { dst, sampler, u, v, layer } =>
            (SamplerOp::Array(sampler), dst, v3(u, v, layer), 3),
        Op::Sample2DArrayLod { dst, sampler, uvl, lod } =>
            (SamplerOp::ArrayLod(sampler), dst, v3x(uvl, lod), 4),
        Op::Sample3D { dst, sampler, u, v, w } => (SamplerOp::D3(sampler), dst, v3(u, v, w), 3),
        Op::Sample3DLod { dst, sampler, uvw, lod } =>
            (SamplerOp::D3Lod(sampler), dst, v3x(uvw, lod), 4),
        Op::TexelFetch2DArray { dst, sampler, xyl, lod } =>
            (SamplerOp::FetchArray(sampler), dst, v3x(xyl, lod), 4),
        Op::TexelFetch3D { dst, sampler, xyz, lod } =>
            (SamplerOp::Fetch3D(sampler), dst, v3x(xyz, lod), 4),
        _ => return None,
    };
    Some((sop, dst, coords, n))
}

/// `TextureSize3D`: one sampler query per lane LOD, splat when every lane shares lane 0's.
#[cold]
#[inline(never)]
fn exec_texture_size_3d(regs: &mut [Lane16], ctx: &Ctx<'_>, dst: u16, sampler: u8, lod: u16) {
    let lod_vals = lod_values(regs, lod);
    let first = lod_vals[0];
    let (w, h, d) = ctx.samplers.texture_size_3d(sampler as usize, first);
    if lod_vals.iter().all(|&v| v == first) {
        wr(regs, dst, Lane16::splat_i32(w as i32));
        wr(regs, dst.wrapping_add(1), Lane16::splat_i32(h as i32));
        wr(regs, dst.wrapping_add(2), Lane16::splat_i32(d as i32));
        return;
    }
    let mut sizes = [[0u32; 16]; 3];
    for (i, &level) in lod_vals.iter().enumerate() {
        let (wi, hi, di) = if level == first {
            (w, h, d)
        } else {
            ctx.samplers.texture_size_3d(sampler as usize, level)
        };
        sizes[0][i] = wi;
        sizes[1][i] = hi;
        sizes[2][i] = di;
    }
    for (k, xs) in sizes.into_iter().enumerate() {
        let lane = Lane16::from_array(xs.map(f32::from_bits));
        wr(regs, dst.wrapping_add(k as u16), lane);
    }
}

/// Cold texture forms that `exec_sample` does not batch: the shadow compares and the 3D size
/// query.
#[cold]
#[inline(never)]
fn exec_sample_cold(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    let zero = Lane16::zero();
    macro_rules! at {
        ($r:expr) => {
            regs.get(usize::from($r)).unwrap_or(&zero)
        };
    }
    macro_rules! shadow {
        ($dst:expr, $sampler:expr, $call:ident, $($r:expr),+) => {{
            let value = ctx.samplers.$call($sampler as usize, $(at!($r)),+, active);
            let old = rd(regs, $dst);
            wr(regs, $dst, Lane16::select(*active, value, old));
        }};
    }
    match op {
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => shadow!(dst, sampler, sample_2d_shadow_16, u, v, ref_z),
        Op::SampleCubeShadow {
            dst,
            sampler,
            dir,
            ref_z,
        } => shadow!(
            dst,
            sampler,
            sample_cube_shadow_16,
            dir,
            dir.wrapping_add(1),
            dir.wrapping_add(2),
            ref_z
        ),
        Op::Sample2DArrayShadow {
            dst,
            sampler,
            uvl,
            ref_z,
        } => shadow!(
            dst,
            sampler,
            sample_2d_array_shadow_16,
            uvl,
            uvl.wrapping_add(1),
            uvl.wrapping_add(2),
            ref_z
        ),
        Op::TextureSize3D { dst, sampler, lod } => {
            exec_texture_size_3d(regs, ctx, dst, sampler, lod);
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
fn sample_window<'a>(
    regs: &'a mut [Lane16],
    dst: usize,
    inputs: &[usize],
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

/// The two 2D lookups share the batch path; both interpreters call these wrappers, so
/// `wasm-opt -O3` cannot fold them into either dispatch loop.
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
    let op = SamplerOp::Lod2D(sampler);
    sample_batch(
        regs,
        ctx,
        active,
        all_active,
        op,
        usize::from(dst),
        &v3(u, v, lod)[..3],
    );
}

/// Fetches `TexelFetch2D` through the shared batch path.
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
    let op = SamplerOp::Fetch2D(sampler);
    sample_batch(
        regs,
        ctx,
        active,
        all_active,
        op,
        usize::from(dst),
        &v3(x, y, lod)[..3],
    );
}
