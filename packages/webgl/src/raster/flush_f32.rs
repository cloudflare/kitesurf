// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::texture::{f16_to_f32_x4, f16x8_to_f32x4_pair, f32x4_pair_to_f16x8, f32x4_to_f16x4};
use std::rc::Rc;

/// Visits every live lane of a 2x2 quad mask with an in-bounds origin, with its linear index.
#[inline(always)]
fn each_plane_lane(
    mut m: u32,
    px0: i32,
    py0: i32,
    width: usize,
    height: usize,
    mut f: impl FnMut(usize, usize),
) {
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
            continue;
        }
        f(li, py as usize * width + px as usize);
    }
}

/// Visits every live lane of a 2x2 quad whose origin is not negative, with its linear
/// index. The caller bounds-checks the index against its plane.
#[inline(always)]
fn each_lane_from_origin(
    mut m: u32,
    px0: i32,
    py0: i32,
    width: usize,
    mut f: impl FnMut(usize, usize),
) {
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px >= 0 && py >= 0 {
            f(li, py as usize * width + px as usize);
        }
    }
}

/// Live lane mask of one quad for an MRT pass: alive lanes that also pass early-Z.
#[inline(always)]
fn mrt_quad_mask(ql: usize, alive_bits: u32, early: u32) -> u32 {
    let lane0 = ql * 4;
    ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF)
}

/// Full-quad MRT depth loop, kept out of line so the flush dispatcher keeps one frame.
pub(super) fn flush_mrt_depth_loop(
    batch: &Batch,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let m = mrt_quad_mask(ql, alive_bits, early);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
            store_depth_row2(buf, base, zs[0], zs[1]);
            store_depth_row2(buf, base + width, zs[2], zs[3]);
            continue;
        }
        let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
        each_lane_from_origin(m, px0, py0, width, |li, idx| {
            if let Some(slot) = buf.get_mut(idx) {
                *slot = zs[li];
            }
        });
    }
}

pub(super) type MrtDepthLoopFn = for<'a, 'b> fn(&'a Batch, u32, u32, &'b mut [f32], usize, usize);
pub(super) const MRT_DEPTH_LOOP: [MrtDepthLoopFn; 2] = [flush_mrt_depth_loop, flush_mrt_depth_loop];

/// Full-quad `Rgba32F` MRT loop, kept out of line so the flush dispatcher keeps one frame.
pub(super) fn flush_mrt_rgba32f_loop(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let m = mrt_quad_mask(ql, alive_bits, early);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            let [c0, c1, c2, c3] = Lane4::transpose4([
                batch.outs[i][0].0[ql],
                batch.outs[i][1].0[ql],
                batch.outs[i][2].0[ql],
                batch.outs[i][3].0[ql],
            ]);
            store_f32_row_pair2(floats, base * 4, c0.to_f32s(), c1.to_f32s());
            store_f32_row_pair2(floats, (base + width) * 4, c2.to_f32s(), c3.to_f32s());
            continue;
        }
        let rs = batch.outs[i][0].0[ql].to_f32s();
        let gs = batch.outs[i][1].0[ql].to_f32s();
        let bs = batch.outs[i][2].0[ql].to_f32s();
        let as_ = batch.outs[i][3].0[ql].to_f32s();
        each_lane_from_origin(m, px0, py0, width, |li, idx| {
            let base = idx * 4;
            if let Some(dst) = floats.get_mut(base..base + 4) {
                dst[0] = rs[li];
                dst[1] = gs[li];
                dst[2] = bs[li];
                dst[3] = as_[li];
            }
        });
    }
}

pub(super) type MrtRgba32fLoopFn =
    for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [f32], usize, usize);
pub(super) const MRT_RGBA32F_LOOP: [MrtRgba32fLoopFn; 2] =
    [flush_mrt_rgba32f_loop, flush_mrt_rgba32f_loop];

/// Full-quad `Rgba8` MRT loop, kept out of line so the flush dispatcher keeps one frame.
pub(super) fn flush_mrt_rgba8_loop(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
    height: usize,
) {
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let m = mrt_quad_mask(ql, alive_bits, early);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        let w = pack_rgba8_quad_or_words(
            batch.outs[i][0].0[ql],
            batch.outs[i][1].0[ql],
            batch.outs[i][2].0[ql],
            batch.outs[i][3].0[ql],
            0,
        );
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
            let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
            let top_base = base * 4;
            if let Some(dst) = bytes.get_mut(top_base..top_base + 8) {
                dst.copy_from_slice(&top.to_le_bytes());
            }
            let bot_base = (base + width) * 4;
            if let Some(dst) = bytes.get_mut(bot_base..bot_base + 8) {
                dst.copy_from_slice(&bot.to_le_bytes());
            }
            continue;
        }
        each_lane_from_origin(m, px0, py0, width, |li, idx| {
            let base = idx * 4;
            if let Some(dst) = bytes.get_mut(base..base + 4) {
                dst.copy_from_slice(&w[li].to_le_bytes());
            }
        });
    }
}

pub(super) type MrtRgba8LoopFn =
    for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [u8], usize, usize);
pub(super) const MRT_RGBA8_LOOP: [MrtRgba8LoopFn; 2] = [flush_mrt_rgba8_loop, flush_mrt_rgba8_loop];

/// Writes one already-bounds-checked `Rgba32F` pixel chunk, adding the destination for
/// additive blends. The `[f32; 4]` assignment lowers to one `v128.load`/`v128.store` pair.
#[inline(always)]
fn store_f32_chunk(dst: &mut [f32; 4], src: [f32; 4], additive: bool, force: bool) {
    let mut out = if additive {
        let cur = *dst;
        [
            src[0] + cur[0],
            src[1] + cur[1],
            src[2] + cur[2],
            src[3] + cur[3],
        ]
    } else {
        src
    };
    if force {
        out[3] = 1.0;
    }
    *dst = out;
}

/// Stores one `Rgba16F` pixel into a 4-half slice, using SIMD `f16_to_f32_x4` when adding.
#[inline(always)]
fn store_f16_chunk<const ADDITIVE: bool>(dst: &mut [u16], src: Lane4, force: bool) {
    let val = if ADDITIVE {
        src.add(f16_to_f32_x4([dst[0], dst[1], dst[2], dst[3]]))
    } else {
        src
    };
    let mut halves = f32x4_to_f16x4(val);
    if force {
        halves[3] = 0x3C00;
    }
    dst[..4].copy_from_slice(&halves);
}

/// Stores two adjacent `Rgba16F` pixels into an already-bounds-checked 8-half row chunk.
#[inline(always)]
fn store_f16_row8<const ADDITIVE: bool>(dst: &mut [u16; 8], p0: Lane4, p1: Lane4, force: bool) {
    if ADDITIVE {
        let (d0, d1) = f16x8_to_f32x4_pair(dst);
        *dst = f32x4_pair_to_f16x8(p0.add(d0), p1.add(d1), force);
    } else {
        *dst = f32x4_pair_to_f16x8(p0, p1, force);
    }
}

/// Stores one `Rgba32F` pixel directly, adding the destination for additive blends.
#[inline(always)]
pub(super) fn store_f32_pixel(
    floats: &mut [f32],
    base: usize,
    src: [f32; 4],
    additive: bool,
    force: bool,
) {
    let Some(dst) = floats.get_mut(base..base + 4) else {
        return;
    };
    let Ok(dst) = <&mut [f32; 4]>::try_from(dst) else {
        return;
    };
    store_f32_chunk(dst, src, additive, force);
}

/// Masked or clipped `Rgba16F` quad, outlined so the full-quad fast path stays small.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_f16_partial_quad<const ADDITIVE: bool>(
    halves: &mut [u16],
    width: usize,
    height: usize,
    px0: i32,
    py0: i32,
    qm: u32,
    pixels: [Lane4; 4],
    force: bool,
) {
    each_plane_lane(qm, px0, py0, width, height, |li, idx| {
        let base = idx * 4;
        if let Some(dst) = halves.get_mut(base..base + 4) {
            store_f16_chunk::<ADDITIVE>(dst, pixels[li], force);
        }
    });
}

/// Writes one 2x2 `Rgba16F` quad.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_f16_quad<const ADDITIVE: bool>(
    halves: &mut [u16],
    width: usize,
    height: usize,
    px0: i32,
    py0: i32,
    qm: u32,
    pixels: [Lane4; 4],
    force: bool,
) {
    if qm == 0xF
        && px0 >= 0
        && py0 >= 0
        && (px0 as usize) + 1 < width
        && (py0 as usize) + 1 < height
    {
        let row0 = (py0 as usize * width + px0 as usize) * 4;
        let row1 = row0 + width * 4;
        if row1 + 8 <= halves.len() {
            if let Ok(top) = <&mut [u16; 8]>::try_from(&mut halves[row0..row0 + 8]) {
                store_f16_row8::<ADDITIVE>(top, pixels[0], pixels[1], force);
            }
            if let Ok(bot) = <&mut [u16; 8]>::try_from(&mut halves[row1..row1 + 8]) {
                store_f16_row8::<ADDITIVE>(bot, pixels[2], pixels[3], force);
            }
            return;
        }
    }
    write_f16_partial_quad::<ADDITIVE>(halves, width, height, px0, py0, qm, pixels, force);
}

/// Writes one masked 2x2 `Rgba32F` quad with its depth lanes. Full, partial, and clipped
/// quads share this path, so the store stays a single per-pixel loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_f32_quad<const ADDITIVE: bool>(
    floats: &mut [f32],
    mut depth: Option<&mut [f32]>,
    width: usize,
    height: usize,
    px0: i32,
    py0: i32,
    qm: u32,
    pixels: [Lane4; 4],
    zs: [f32; 4],
    force: bool,
) {
    each_plane_lane(qm, px0, py0, width, height, |li, idx| {
        if let Some(buf) = depth.as_deref_mut() {
            if let Some(slot) = buf.get_mut(idx) {
                *slot = zs[li];
            }
        }
        store_f32_pixel(floats, idx * 4, pixels[li].to_f32s(), ADDITIVE, force);
    });
}

/// MRT untiled commit: reads the lane's outputs from the batch, outlined for clean codegen.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_mrt(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
    batch: &Batch,
    lane: usize,
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, depth, front);
    for i in 0..color_count.min(MAX_MRT_OUTPUTS) {
        let (r, g, b, a) = batch_out_rgba(batch, i, lane);
        write_pixel_att(state, target, idx, i, r, g, b, a);
    }
}

impl<'a> Raster<'a> {
    /// Batched single-attachment `Rgba32F`/`Rgba16F` flush: writes each live quad straight
    /// into the color plane, adding the destination for additive blends. Opaque and
    /// additive blends are separate monomorphizations so the store stays branch-free.
    #[inline(never)]
    pub(super) fn flush_f32_target_quads<const ADDITIVE: bool>(&mut self, write_mask: u32) {
        if write_mask != 0 {
            self.target.samples_passed = true;
        }
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let batch = &*self.batch;
        let RenderTarget {
            width: target_w,
            height: target_h,
            colors,
            depth,
            ..
        } = &mut *self.target;
        let width = *target_w as usize;
        let height = *target_h as usize;
        let cap = width * height;
        match colors.get_mut(0) {
            Some(Some(ColorPlane::Rgba32F(rc))) => {
                let Some(floats) = Rc::get_mut(rc).map(Vec::as_mut_slice) else {
                    debug_assert!(false, "rasterizer float plane must be uniquely owned");
                    return;
                };
                #[cfg(test)]
                {
                    self.f32_fast_flushes += 1;
                }
                debug_assert_eq!(floats.len(), height * width * 4, "float plane mismatch");
                if floats.len() < height * width * 4 {
                    return;
                }
                let mut depth_px: Option<&mut [f32]> = if write_depth {
                    let d = crate::target::depth_plane_mut(depth).and_then(|b| b.get_mut(..cap));
                    debug_assert!(d.is_some(), "depth plane must match target size");
                    d
                } else {
                    None
                };
                for q in 0..batch.quads {
                    let ql = q & QUAD_MASK;
                    let qm = (write_mask >> (ql * 4)) & 0xF;
                    if qm == 0 {
                        continue;
                    }
                    let color = Lane4::transpose4([
                        batch.outs[0][0].0[ql],
                        batch.outs[0][1].0[ql],
                        batch.outs[0][2].0[ql],
                        batch.outs[0][3].0[ql],
                    ]);
                    let zs = if write_depth {
                        sanitize_depth_lane(batch.depth[ql]).to_f32s()
                    } else {
                        [0.0; 4]
                    };
                    write_f32_quad::<ADDITIVE>(
                        floats,
                        depth_px.as_deref_mut(),
                        width,
                        height,
                        batch.qx[ql],
                        batch.qy[ql],
                        qm,
                        color,
                        zs,
                        force,
                    );
                }
            }
            Some(Some(ColorPlane::Rgba16F(rc))) => {
                let halves = Rc::make_mut(rc).as_mut_slice();
                debug_assert_eq!(halves.len(), cap * 4, "f16 plane mismatch");
                if halves.len() < cap * 4 {
                    return;
                }
                if write_depth {
                    let buf = crate::target::depth_plane_mut(depth).and_then(|b| b.get_mut(..cap));
                    if let Some(buf) = buf {
                        flush_mrt_depth_loop(batch, write_mask, write_mask, buf, width, height);
                    }
                }
                for q in 0..batch.quads {
                    let ql = q & QUAD_MASK;
                    let qm = (write_mask >> (ql * 4)) & 0xF;
                    if qm == 0 {
                        continue;
                    }
                    let [c0, c1, c2, c3] = Lane4::transpose4([
                        batch.outs[0][0].0[ql],
                        batch.outs[0][1].0[ql],
                        batch.outs[0][2].0[ql],
                        batch.outs[0][3].0[ql],
                    ]);
                    write_f16_quad::<ADDITIVE>(
                        halves,
                        width,
                        height,
                        batch.qx[ql],
                        batch.qy[ql],
                        qm,
                        [c0, c1, c2, c3],
                        force,
                    );
                }
            }
            _ => {}
        }
    }
}
