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

/// Writes one 2x2 `Rgba16F` quad. `BROADCAST` marks a VRS quad whose four pixels share one
/// centre colour, so the fast path encodes it once and duplicates the four halves per row.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_f16_quad<const ADDITIVE: bool, const BROADCAST: bool>(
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
            if BROADCAST && !ADDITIVE {
                let pair = f32x4_pair_to_f16x8(pixels[0], pixels[0], force);
                halves[row0..row0 + 8].copy_from_slice(&pair);
                halves[row1..row1 + 8].copy_from_slice(&pair);
            } else {
                if let Ok(top) = <&mut [u16; 8]>::try_from(&mut halves[row0..row0 + 8]) {
                    store_f16_row8::<ADDITIVE>(top, pixels[0], pixels[1], force);
                }
                if let Ok(bot) = <&mut [u16; 8]>::try_from(&mut halves[row1..row1 + 8]) {
                    store_f16_row8::<ADDITIVE>(bot, pixels[2], pixels[3], force);
                }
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

/// Reborrows an optional depth slice for one call without consuming the option.
#[inline(always)]
fn reborrow_depth<'a, 'b: 'a>(depth: &'a mut Option<&'b mut [f32]>) -> Option<&'a mut [f32]> {
    match depth {
        Some(buf) => Some(&mut **buf),
        None => None,
    }
}

/// Writes full-resolution depth for a VRS batch in quad order.
#[inline(never)]
fn flush_vrs_f32_generic_depth(batch: &Batch, buf: &mut [f32], width: usize, height: usize) {
    let n = batch.vrs_quads.min(VRS_QUADS);
    for q in 0..n {
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let zs = sanitize_depth_lane(batch.vrs_depth[q]).to_f32s();
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let base = py0 as usize * width + px0 as usize;
            store_depth_row2(buf, base, zs[0], zs[1]);
            store_depth_row2(buf, base + width, zs[2], zs[3]);
            continue;
        }
        each_plane_lane(m, px0, py0, width, height, |li, idx| {
            if let Some(slot) = buf.get_mut(idx) {
                *slot = zs[li];
            }
        });
    }
}

/// Writes one quad's two colour row pairs from its shared `Lane4` colour.
#[inline(always)]
fn write_vrs_f32_quad_rows<const ADDITIVE: bool>(
    floats: &mut [f32],
    base: usize,
    width: usize,
    color: Lane4,
    alpha_mask: Lane4,
    alpha_one: Lane4,
) {
    let top = base * 4;
    let bot = (base + width) * 4;
    if ADDITIVE {
        add_f32_row_pair(floats, top, color, alpha_mask, alpha_one);
        add_f32_row_pair(floats, bot, color, alpha_mask, alpha_one);
    } else {
        store_f32_row_pair(floats, top, color);
        store_f32_row_pair(floats, bot, color);
    }
}

/// True when a full 16-quad VRS batch tiles one in-bounds row contiguously.
#[cfg(test)]
#[inline(never)]
fn vrs_f32_full_row(batch: &Batch, width: usize, height: usize) -> bool {
    let count = batch.vrs_quads.min(VRS_QUADS);
    let [x0, y0] = unpack_vrs_origin(batch.vrs_pos[0]);
    if x0 < 0 || y0 < 0 || (y0 as usize) + 1 >= height {
        return false;
    }
    if (x0 as usize) + 2 * VRS_QUADS > width {
        return false;
    }
    let expected_y = u64::from(y0 as u32) << 32;
    let x0u = x0 as u32;
    let mut q = 0;
    while q < count {
        let expected = u64::from(x0u + 2 * q as u32) | expected_y;
        if vrs_mask_ok(batch.vrs_mask[q]) != 0xF || batch.vrs_pos[q] != expected {
            return false;
        }
        q += 1;
    }
    true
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
                    write_f16_quad::<ADDITIVE, false>(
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

    /// `Rgba32F`/`Rgba16F` VRS flush: broadcasts each quad centre to its covered pixels and
    /// writes full-resolution depth, adding the destination for additive blends.
    #[inline(never)]
    pub(super) fn flush_vrs_f32<const ADDITIVE: bool>(&mut self) {
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let batch = &*self.batch;
        let n = batch.vrs_quads.min(VRS_QUADS);
        let RenderTarget {
            width: target_w,
            height: target_h,
            colors,
            depth,
            ..
        } = &mut *self.target;
        let width = *target_w as usize;
        let height = *target_h as usize;
        let mut depth_slice: Option<&mut [f32]> = if write_depth {
            crate::target::depth_plane_mut(depth)
        } else {
            None
        };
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
                if n == 0 {
                    return;
                }
                if let Some(buf) = reborrow_depth(&mut depth_slice) {
                    flush_vrs_f32_generic_depth(batch, buf, width, height);
                }
                let alpha_mask = if ADDITIVE && force {
                    Lane4::from_bits([0, 0, 0, u32::MAX])
                } else {
                    Lane4::zero()
                };
                let alpha_one = Lane4::from_bits([0, 0, 0, 1.0f32.to_bits()]);
                for q in 0..n {
                    let m = vrs_mask_ok(batch.vrs_mask[q]);
                    if m == 0 {
                        continue;
                    }
                    let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
                    let slot = (q >> 2) & QUAD_MASK;
                    let lane = q & 3;
                    let a = if force {
                        1.0
                    } else {
                        lane_of(batch.outs[0][3].0[slot], lane)
                    };
                    let color = Lane4::from_f32s(
                        lane_of(batch.outs[0][0].0[slot], lane),
                        lane_of(batch.outs[0][1].0[slot], lane),
                        lane_of(batch.outs[0][2].0[slot], lane),
                        a,
                    );
                    let in_bounds = px0 >= 0
                        && py0 >= 0
                        && (px0 as usize) + 1 < width
                        && (py0 as usize) + 1 < height;
                    if m == 0xF && in_bounds {
                        let base = py0 as usize * width + px0 as usize;
                        write_vrs_f32_quad_rows::<ADDITIVE>(
                            floats, base, width, color, alpha_mask, alpha_one,
                        );
                        continue;
                    }
                    write_f32_quad::<ADDITIVE>(
                        floats, None, width, height, px0, py0, m, [color; 4], [0.0; 4], force,
                    );
                }
            }
            Some(Some(ColorPlane::Rgba16F(rc))) => {
                let halves = Rc::make_mut(rc).as_mut_slice();
                if n == 0 {
                    return;
                }
                if let Some(buf) = reborrow_depth(&mut depth_slice) {
                    flush_vrs_f32_generic_depth(batch, buf, width, height);
                }
                for q in 0..n {
                    let m = vrs_mask_ok(batch.vrs_mask[q]);
                    if m == 0 {
                        continue;
                    }
                    let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
                    let slot = (q >> 2) & QUAD_MASK;
                    let lane = q & 3;
                    let color = Lane4::from_f32s(
                        lane_of(batch.outs[0][0].0[slot], lane),
                        lane_of(batch.outs[0][1].0[slot], lane),
                        lane_of(batch.outs[0][2].0[slot], lane),
                        lane_of(batch.outs[0][3].0[slot], lane),
                    );
                    write_f16_quad::<ADDITIVE, true>(
                        halves, width, height, px0, py0, m, [color; 4], force,
                    );
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};

    #[derive(Clone, Copy)]
    struct QuadSpec {
        x: i32,
        y: i32,
        cov: u8,
        early: u8,
        z: [f32; 4],
        rgba: [f32; 4],
    }

    fn test_program() -> CompiledProgram {
        compile_and_link(
            "#version 300 es\nprecision highp float;\nlayout(location = 0) in vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }",
            "#version 300 es\nprecision highp float;\nout vec4 o;\n\
             void main() { o = vec4(1.0); }",
            GlApi::WebGl2,
            &[],
        )
        .expect("program links")
    }

    fn draw_state(w: u32, h: u32) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        }
    }

    fn test_batch(quads: &[QuadSpec]) -> Box<Batch> {
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        batch.vrs_quads = quads.len().min(VRS_QUADS);
        for (q, spec) in quads.iter().enumerate().take(VRS_QUADS) {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            for c in 0..4 {
                let mut vals = batch.outs[0][c].0[slot].to_f32s();
                vals[lane] = spec.rgba[c];
                batch.outs[0][c].0[slot] = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
            }
            batch.vrs_pos[q] = pack_vrs_origin(spec.x, spec.y);
            batch.vrs_mask[q] = u16::from(spec.cov) | (u16::from(spec.early) << 8);
            batch.vrs_depth[q] = Lane4::from_f32s(spec.z[0], spec.z[1], spec.z[2], spec.z[3]);
        }
        batch
    }

    fn run_fast<const ADDITIVE: bool>(
        prog: &CompiledProgram,
        w: u32,
        h: u32,
        force: bool,
        write_depth: bool,
        batch: &mut Batch,
        target: &mut RenderTarget,
    ) {
        let st = draw_state(w, h);
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            height: h as f32,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: target.depth.is_some(),
            has_stencil: false,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: false,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: false,
            force_opaque_alpha: force,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        });
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        };
        let mut raster = Raster::new(
            &mut ctx,
            &[],
            &[],
            batch,
            target,
            None,
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        raster.flush_write_depth = write_depth;
        raster.flush_vrs_f32::<ADDITIVE>();
    }

    fn reference_flush<const ADDITIVE: bool>(
        batch: &Batch,
        floats: &mut [f32],
        mut depth: Option<&mut [f32]>,
        width: usize,
        height: usize,
        write_depth: bool,
        force: bool,
    ) {
        let n = batch.vrs_quads.min(VRS_QUADS);
        let alpha_mask = if ADDITIVE && force {
            Lane4::from_bits([0, 0, 0, u32::MAX])
        } else {
            Lane4::zero()
        };
        let alpha_one = Lane4::from_bits([0, 0, 0, 1.0f32.to_bits()]);
        for q in 0..n {
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            let color = [
                lane_of(batch.outs[0][0].0[slot], lane),
                lane_of(batch.outs[0][1].0[slot], lane),
                lane_of(batch.outs[0][2].0[slot], lane),
                lane_of(batch.outs[0][3].0[slot], lane),
            ];
            let in_bounds =
                px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
            if m == 0xF && in_bounds {
                let base = py0 as usize * width + px0 as usize;
                if let Some(buf) = depth.as_deref_mut() {
                    let zs = sanitize_depth_lane(batch.vrs_depth[q]).to_f32s();
                    store_depth_row2(buf, base, zs[0], zs[1]);
                    store_depth_row2(buf, base + width, zs[2], zs[3]);
                }
                let src = Lane4::from_f32s(color[0], color[1], color[2], color[3]);
                for idx in [base, base + 1, base + width, base + width + 1] {
                    let Some(dst) = floats.get_mut(idx * 4..idx * 4 + 4) else {
                        continue;
                    };
                    let cur = Lane4::from_f32s(dst[0], dst[1], dst[2], dst[3]);
                    let out = if ADDITIVE {
                        Lane4::select(alpha_mask, alpha_one, src.add(cur))
                    } else {
                        src
                    };
                    let mut px = out.to_f32s();
                    if force {
                        px[3] = 1.0;
                    }
                    dst.copy_from_slice(&px);
                }
            } else {
                let zs = sanitize_depth_lane(batch.vrs_depth[q]).to_f32s();
                let mut bits = m;
                while bits != 0 {
                    let li = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let px = px0 + (li as i32 & 1);
                    let py = py0 + (li as i32 >> 1);
                    if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                        continue;
                    }
                    let idx = py as usize * width + px as usize;
                    if write_depth {
                        if let Some(buf) = depth.as_deref_mut() {
                            if let Some(slot) = buf.get_mut(idx) {
                                *slot = zs[li & 3];
                            }
                        }
                    }
                    store_f32_pixel(floats, idx * 4, color, ADDITIVE, force);
                }
            }
        }
    }

    fn assert_same_planes(a: &RenderTarget, b: &RenderTarget, label: &str) {
        let fa = match a.colors[0].as_ref().expect("color") {
            ColorPlane::Rgba32F(v) => v,
            _ => panic!("{label}: expected Rgba32F"),
        };
        let fb = match b.colors[0].as_ref().expect("color") {
            ColorPlane::Rgba32F(v) => v,
            _ => panic!("{label}: expected Rgba32F"),
        };
        assert_eq!(fa.len(), fb.len(), "{label}: color length");
        for (i, (x, y)) in fa.iter().zip(fb.iter()).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "{label}: color lane {i}");
        }
        match (&a.depth, &b.depth) {
            (Some(da), Some(db)) => {
                assert_eq!(da.len(), db.len(), "{label}: depth length");
                for (i, (x, y)) in da.iter().zip(db.iter()).enumerate() {
                    assert_eq!(x.to_bits(), y.to_bits(), "{label}: depth {i}");
                }
            }
            (None, None) => {}
            _ => panic!("{label}: depth presence mismatch"),
        }
    }

    fn default_color_init(n: usize) -> Vec<f32> {
        (0..n * 4)
            .map(|i| {
                if i % 19 == 0 {
                    f32::NAN
                } else if i % 23 == 0 {
                    f32::INFINITY
                } else {
                    ((i % 31) as f32 - 15.0) * 0.25
                }
            })
            .collect()
    }

    fn default_depth_init(n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.5 + (i % 17) as f32 * 0.01).collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pair(
        prog: &CompiledProgram,
        w: u32,
        h: u32,
        force: bool,
        write_depth: bool,
        depth_present: bool,
        additive: bool,
        batch: &mut Batch,
        color_init: &[f32],
        depth_init: &[f32],
    ) -> (RenderTarget, RenderTarget) {
        let mut fast =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], depth_present, false)
                .expect("render target");
        if let Some(v) = fast.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
            v.copy_from_slice(color_init);
        }
        if depth_present {
            crate::target::depth_plane_mut(&mut fast.depth)
                .expect("depth")
                .copy_from_slice(depth_init);
        }
        let mut reference = fast.clone();
        if additive {
            run_fast::<true>(prog, w, h, force, write_depth, batch, &mut fast);
        } else {
            run_fast::<false>(prog, w, h, force, write_depth, batch, &mut fast);
        }
        let RenderTarget { colors, depth, .. } = &mut reference;
        let floats = colors[0]
            .as_mut()
            .expect("color")
            .as_f32_mut()
            .expect("expected Rgba32F");
        let mut depth_slice = if write_depth {
            crate::target::depth_plane_mut(depth)
        } else {
            None
        };
        if additive {
            reference_flush::<true>(
                batch,
                floats,
                reborrow_depth(&mut depth_slice),
                w as usize,
                h as usize,
                write_depth,
                force,
            );
        } else {
            reference_flush::<false>(
                batch,
                floats,
                reborrow_depth(&mut depth_slice),
                w as usize,
                h as usize,
                write_depth,
                force,
            );
        }
        (fast, reference)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_case(
        prog: &CompiledProgram,
        w: u32,
        h: u32,
        force: bool,
        write_depth: bool,
        depth_present: bool,
        quads: &[QuadSpec],
        label: &str,
    ) {
        let mut batch = test_batch(quads);
        let n = (w * h) as usize;
        let color_init = default_color_init(n);
        let depth_init = default_depth_init(n);
        for additive in [false, true] {
            let (fast, reference) = run_pair(
                prog,
                w,
                h,
                force,
                write_depth,
                depth_present,
                additive,
                &mut batch,
                &color_init,
                &depth_init,
            );
            assert_same_planes(&fast, &reference, &format!("{label} additive={additive}"));
        }
    }

    #[test]
    fn vrs_f32_contiguous_full_row_matches_reference() {
        let prog = test_program();
        let (w, h) = (64u32, 8u32);
        let colors = [
            [0.25f32, 0.5, 0.75, 0.125],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [2.5, -3.0, 1e30, 0.0],
            [1.0, 0.0, 0.5, 1.0],
        ];
        let depths = [
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30f32],
            [0.25, 0.5, 0.75, 1.0],
            [-1.0, 2.0, 0.0, 0.5],
            [0.125, 0.125, 0.875, 0.875],
        ];
        let mut quads = Vec::new();
        for q in 0..VRS_QUADS {
            quads.push(QuadSpec {
                x: 4 + 2 * q as i32,
                y: 2,
                cov: 0xF,
                early: 0xF,
                z: depths[q % depths.len()],
                rgba: colors[q % colors.len()],
            });
        }
        let mut batch = test_batch(&quads);
        assert!(
            vrs_f32_full_row(&batch, w as usize, h as usize),
            "expected contiguous full row"
        );
        let n = (w * h) as usize;
        let color_init = default_color_init(n);
        let depth_init = default_depth_init(n);
        for additive in [false, true] {
            for force in [false, true] {
                for write_depth in [false, true] {
                    for depth_present in [false, true] {
                        let label = format!(
                            "additive={additive} force={force} write_depth={write_depth} \
                             depth_present={depth_present}"
                        );
                        let (fast, reference) = run_pair(
                            &prog,
                            w,
                            h,
                            force,
                            write_depth,
                            depth_present,
                            additive,
                            &mut batch,
                            &color_init,
                            &depth_init,
                        );
                        assert_same_planes(&fast, &reference, &label);
                        if depth_present && write_depth {
                            let d = fast.depth.as_ref().expect("depth");
                            assert_eq!(
                                d[(2 * w + 4) as usize].to_bits(),
                                1.0f32.to_bits(),
                                "{label}: NaN depth"
                            );
                            assert_eq!(
                                d[(2 * w + 5) as usize].to_bits(),
                                1.0f32.to_bits(),
                                "{label}: +Inf depth"
                            );
                            assert_eq!(
                                d[(3 * w + 4) as usize].to_bits(),
                                1.0f32.to_bits(),
                                "{label}: -Inf depth"
                            );
                            assert_eq!(
                                d[(3 * w + 5) as usize].to_bits(),
                                1.0f32.to_bits(),
                                "{label}: huge depth clamp"
                            );
                        } else if depth_present {
                            let d = fast.depth.as_ref().expect("depth");
                            assert_eq!(d.as_slice(), &depth_init[..], "{label}: depth untouched");
                        }
                        if force {
                            let f = match fast.colors[0].as_ref().expect("color") {
                                ColorPlane::Rgba32F(v) => v,
                                _ => panic!("expected Rgba32F"),
                            };
                            assert_eq!(
                                f[((2 * w + 4) * 4 + 3) as usize].to_bits(),
                                1.0f32.to_bits(),
                                "{label}: forced alpha"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn vrs_f32_noncontiguous_partial_and_oob_matches_reference() {
        let prog = test_program();
        let (w, h) = (17u32, 9u32);
        let quads = vec![
            QuadSpec {
                x: 2,
                y: 2,
                cov: 0xF,
                early: 0xF,
                z: [0.1, 0.2, 0.3, 0.4],
                rgba: [0.2, 0.3, 0.4, 0.5],
            },
            QuadSpec {
                x: 4,
                y: 2,
                cov: 0xF,
                early: 0x5,
                z: [f32::NAN, 0.5, 0.25, 0.75],
                rgba: [0.9, 0.1, 0.2, 0.6],
            },
            QuadSpec {
                x: 2,
                y: 4,
                cov: 0x3,
                early: 0x3,
                z: [0.2, 0.4, 0.6, 0.8],
                rgba: [0.1, 0.8, 0.3, 0.7],
            },
            QuadSpec {
                x: 6,
                y: 4,
                cov: 0xF,
                early: 0xA,
                z: [-1.0, 2.0, f32::INFINITY, f32::NEG_INFINITY],
                rgba: [0.5, 0.5, 0.5, 0.5],
            },
            QuadSpec {
                x: 2,
                y: 2,
                cov: 0xF,
                early: 0xF,
                z: [0.3, 0.3, 0.3, 0.3],
                rgba: [0.7, 0.2, 0.1, 0.9],
            },
            QuadSpec {
                x: -2,
                y: 0,
                cov: 0xF,
                early: 0xF,
                z: [0.5; 4],
                rgba: [1.0, 0.0, 0.0, 1.0],
            },
            QuadSpec {
                x: (w as i32) - 1,
                y: 0,
                cov: 0xF,
                early: 0xF,
                z: [0.5; 4],
                rgba: [0.0, 1.0, 0.0, 1.0],
            },
            QuadSpec {
                x: 0,
                y: (h as i32) - 1,
                cov: 0xF,
                early: 0xF,
                z: [0.5; 4],
                rgba: [0.0, 0.0, 1.0, 1.0],
            },
            QuadSpec {
                x: (w as i32) + 3,
                y: (h as i32) + 2,
                cov: 0xF,
                early: 0xF,
                z: [0.5; 4],
                rgba: [1.0; 4],
            },
            QuadSpec {
                x: 0,
                y: 0,
                cov: 0x0,
                early: 0xF,
                z: [0.5; 4],
                rgba: [0.3; 4],
            },
            QuadSpec {
                x: 8,
                y: 6,
                cov: 0xF,
                early: 0x0,
                z: [0.5; 4],
                rgba: [0.4; 4],
            },
            QuadSpec {
                x: 10,
                y: 6,
                cov: 0x5,
                early: 0xF,
                z: [0.1, 0.9, 0.2, 0.8],
                rgba: [0.6, 0.1, 0.9, 0.4],
            },
            QuadSpec {
                x: 12,
                y: 6,
                cov: 0xA,
                early: 0xF,
                z: [f32::NAN, f32::NAN, f32::INFINITY, 0.25],
                rgba: [f32::NAN, f32::INFINITY, 0.0, -0.0],
            },
            QuadSpec {
                x: 14,
                y: 6,
                cov: 0xF,
                early: 0xF,
                z: [0.0, 1.0, 0.5, 0.5],
                rgba: [0.2, 0.4, 0.6, 0.8],
            },
            QuadSpec {
                x: 0,
                y: 8,
                cov: 0x1,
                early: 0x1,
                z: [0.2; 4],
                rgba: [0.8; 4],
            },
            QuadSpec {
                x: 3,
                y: 3,
                cov: 0xF,
                early: 0xF,
                z: [0.6, 0.4, 0.2, 0.8],
                rgba: [0.3, 0.6, 0.9, 0.1],
            },
        ];
        assert!(
            !vrs_f32_full_row(&test_batch(&quads), w as usize, h as usize),
            "non-contiguous batch must take the generic path"
        );
        for force in [false, true] {
            for write_depth in [false, true] {
                for depth_present in [false, true] {
                    let label = format!(
                        "force={force} write_depth={write_depth} depth_present={depth_present}"
                    );
                    check_case(
                        &prog,
                        w,
                        h,
                        force,
                        write_depth,
                        depth_present,
                        &quads,
                        &label,
                    );
                }
            }
        }
    }

    #[test]
    fn vrs_f32_contiguous_clipped_and_partial_fall_back() {
        let prog = test_program();
        let full: Vec<QuadSpec> = (0..VRS_QUADS)
            .map(|q| QuadSpec {
                x: 4 + 2 * q as i32,
                y: 2,
                cov: 0xF,
                early: 0xF,
                z: [0.25, 0.5, 0.75, 1.0],
                rgba: [0.2, 0.4, 0.6, 0.8],
            })
            .collect();
        let mut clipped_x = full.clone();
        clipped_x[VRS_QUADS - 1].x += 10;
        let mut clipped_y = full.clone();
        clipped_y[0].y = 3;
        let mut partial_mask = full.clone();
        partial_mask[5].early = 0x7;
        let mut narrow: Vec<QuadSpec> = full.clone();
        narrow.truncate(5);
        let cases: [(&str, u32, u32, Vec<QuadSpec>); 4] = [
            ("clipped_x", 64, 8, clipped_x),
            ("clipped_y", 64, 4, clipped_y),
            ("partial_mask", 64, 8, partial_mask),
            ("short_batch", 64, 8, narrow),
        ];
        for (name, w, h, quads) in cases {
            if name != "short_batch" {
                assert!(
                    !vrs_f32_full_row(&test_batch(&quads), w as usize, h as usize),
                    "{name}: must not take the full-row fast path"
                );
            }
            for force in [false, true] {
                for write_depth in [false, true] {
                    let label = format!("{name} force={force} write_depth={write_depth}");
                    check_case(&prog, w, h, force, write_depth, true, &quads, &label);
                }
            }
        }
    }
}
