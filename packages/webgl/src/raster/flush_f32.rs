// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Partial-mask or out-of-bounds VRS `Rgba32F` quad, outlined so the full-quad fast path
/// keeps a small frame and no spills.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn flush_vrs_f32_partial(
    batch: &Batch,
    q: usize,
    floats: &mut [f32],
    mut depth: Option<&mut [f32]>,
    width: usize,
    height: usize,
    additive: bool,
    force: bool,
) {
    let m = vrs_mask_ok(batch.vrs_mask[q]);
    if m == 0 {
        return;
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
    let zs = sanitize_depth_lane(batch.vrs_depth[q]).to_f32s();
    let in_bounds =
        px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
    let base = if in_bounds {
        py0 as usize * width + px0 as usize
    } else {
        0
    };
    let mut bits = m;
    while bits != 0 {
        let li = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let at = if in_bounds {
            base + (li >> 1) * width + (li & 1)
        } else {
            let px = px0 + (li as i32 & 1);
            let py = py0 + (li as i32 >> 1);
            if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                continue;
            }
            py as usize * width + px as usize
        };
        if let Some(buf) = depth.as_deref_mut() {
            if let Some(slot) = buf.get_mut(at) {
                *slot = zs[li & 3];
            }
        }
        store_f32_pixel(floats, at * 4, color, additive, force);
    }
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
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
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
        flush_mrt_depth_partial(batch, q, alive_bits, early, buf, width);
    }
}

pub(super) fn flush_mrt_depth_loop_entry(
    batch: &Batch,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
    height: usize,
) {
    flush_mrt_depth_loop(batch, alive_bits, early, buf, width, height);
}

pub(super) type MrtDepthLoopFn = for<'a, 'b> fn(&'a Batch, u32, u32, &'b mut [f32], usize, usize);
pub(super) const MRT_DEPTH_LOOP: [MrtDepthLoopFn; 2] =
    [flush_mrt_depth_loop, flush_mrt_depth_loop_entry];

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
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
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
        flush_mrt_rgba32f_partial(batch, i, q, alive_bits, early, floats, width);
    }
}

pub(super) fn flush_mrt_rgba32f_loop_entry(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
    height: usize,
) {
    flush_mrt_rgba32f_loop(batch, i, alive_bits, early, floats, width, height);
}

pub(super) type MrtRgba32fLoopFn =
    for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [f32], usize, usize);
pub(super) const MRT_RGBA32F_LOOP: [MrtRgba32fLoopFn; 2] =
    [flush_mrt_rgba32f_loop, flush_mrt_rgba32f_loop_entry];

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
        let lane0 = ql * 4;
        let m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
        if m == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let in_bounds =
            px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
        if m == 0xF && in_bounds {
            let w = pack_rgba8_quad_or_words(
                batch.outs[i][0].0[ql],
                batch.outs[i][1].0[ql],
                batch.outs[i][2].0[ql],
                batch.outs[i][3].0[ql],
                0,
            );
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
        flush_mrt_rgba8_partial(batch, i, q, alive_bits, early, bytes, width);
    }
}

pub(super) fn flush_mrt_rgba8_loop_entry(
    batch: &Batch,
    i: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
    height: usize,
) {
    flush_mrt_rgba8_loop(batch, i, alive_bits, early, bytes, width, height);
}

pub(super) type MrtRgba8LoopFn =
    for<'a, 'b> fn(&'a Batch, usize, u32, u32, &'b mut [u8], usize, usize);
pub(super) const MRT_RGBA8_LOOP: [MrtRgba8LoopFn; 2] =
    [flush_mrt_rgba8_loop, flush_mrt_rgba8_loop_entry];

/// Partial-mask or out-of-bounds MRT depth quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
pub(super) fn flush_mrt_depth_partial(
    batch: &Batch,
    q: usize,
    alive_bits: u32,
    early: u32,
    buf: &mut [f32],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        if let Some(slot) = buf.get_mut(idx) {
            *slot = zs[li];
        }
    }
}

/// Partial-mask or out-of-bounds `Rgba32F` MRT quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
pub(super) fn flush_mrt_rgba32f_partial(
    batch: &Batch,
    i: usize,
    q: usize,
    alive_bits: u32,
    early: u32,
    floats: &mut [f32],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let rs = batch.outs[i][0].0[ql].to_f32s();
    let gs = batch.outs[i][1].0[ql].to_f32s();
    let bs = batch.outs[i][2].0[ql].to_f32s();
    let as_ = batch.outs[i][3].0[ql].to_f32s();
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        let base = idx * 4;
        if let Some(dst) = floats.get_mut(base..base + 4) {
            dst[0] = rs[li];
            dst[1] = gs[li];
            dst[2] = bs[li];
            dst[3] = as_[li];
        }
    }
}

/// Partial-mask or out-of-bounds `Rgba8` MRT quad, outlined from the full-quad flush.
#[cold]
#[inline(never)]
pub(super) fn flush_mrt_rgba8_partial(
    batch: &Batch,
    i: usize,
    q: usize,
    alive_bits: u32,
    early: u32,
    bytes: &mut [u8],
    width: usize,
) {
    let ql = q & QUAD_MASK;
    let lane0 = ql * 4;
    let mut m = ((alive_bits >> lane0) & 0xF) & ((early >> lane0) & 0xF);
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let w = pack_rgba8_quad_or_words(
        batch.outs[i][0].0[ql],
        batch.outs[i][1].0[ql],
        batch.outs[i][2].0[ql],
        batch.outs[i][3].0[ql],
        0,
    );
    while m != 0 {
        let li = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = px0 + (li as i32 & 1);
        let py = py0 + (li as i32 >> 1);
        if px < 0 || py < 0 {
            continue;
        }
        let idx = py as usize * width + px as usize;
        let base = idx * 4;
        if let Some(dst) = bytes.get_mut(base..base + 4) {
            dst.copy_from_slice(&w[li].to_le_bytes());
        }
    }
}

/// Stores one `Rgba32F` pixel directly, adding the destination for additive blends.
/// The `[f32; 4]` assignment lowers to one `v128.load`/`v128.store` pair on wasm.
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
    if color_count > 0 {
        let (r, g, b, a) = batch_out_rgba(batch, 0, lane);
        write_pixel_att(state, target, idx, 0, r, g, b, a);
    }
    if color_count > 1 {
        let (r, g, b, a) = batch_out_rgba(batch, 1, lane);
        write_pixel_att(state, target, idx, 1, r, g, b, a);
    }
    if color_count > 2 {
        let (r, g, b, a) = batch_out_rgba(batch, 2, lane);
        write_pixel_att(state, target, idx, 2, r, g, b, a);
    }
    if color_count > 3 {
        let (r, g, b, a) = batch_out_rgba(batch, 3, lane);
        write_pixel_att(state, target, idx, 3, r, g, b, a);
    }
}

impl<'a> Raster<'a> {
    /// Batched single-attachment `Rgba32F` flush: writes four pixels per quad straight
    /// into the float plane, adding the destination for additive blends.
    #[inline(never)]
    pub(super) fn flush_f32_target_quads(&mut self, write_mask: u32, additive: bool) {
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        #[cfg(test)]
        {
            self.f32_fast_flushes += 1;
        }
        let batch = &*self.batch;
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let Some(Some(ColorPlane::Rgba32F(floats))) = colors.get_mut(0) else {
            return;
        };
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (write_mask >> (ql * 4)) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let sr = batch.outs[0][0].0[ql];
            let sg = batch.outs[0][1].0[ql];
            let sb = batch.outs[0][2].0[ql];
            let sa = batch.outs[0][3].0[ql];
            let zs = if write_depth {
                sanitize_depth_lane(batch.depth[ql]).to_f32s()
            } else {
                [0.0; 4]
            };
            if qm == 0xF
                && px0 >= 0
                && py0 >= 0
                && (px0 as usize) + 1 < width
                && (py0 as usize) + 1 < height
            {
                let top = (py0 as usize * width + px0 as usize) * 4;
                let bot = ((py0 as usize + 1) * width + px0 as usize) * 4;
                let [c0, c1, c2, c3] = Lane4::transpose4([sr, sg, sb, sa]);
                if additive {
                    let write_row = |dst: &mut [f32], first: Lane4, second: Lane4| {
                        let p0 = first.add(Lane4::from_f32s(dst[0], dst[1], dst[2], dst[3]));
                        let p1 = second.add(Lane4::from_f32s(dst[4], dst[5], dst[6], dst[7]));
                        let mut a = p0.to_f32s();
                        let mut b = p1.to_f32s();
                        if force {
                            a[3] = 1.0;
                            b[3] = 1.0;
                        }
                        dst[0..4].copy_from_slice(&a);
                        dst[4..8].copy_from_slice(&b);
                    };
                    if let Some(dst) = floats.get_mut(top..top + 8) {
                        write_row(dst, c0, c1);
                    }
                    if let Some(dst) = floats.get_mut(bot..bot + 8) {
                        write_row(dst, c2, c3);
                    }
                } else {
                    let mut px = [c0.to_f32s(), c1.to_f32s(), c2.to_f32s(), c3.to_f32s()];
                    if force {
                        for pixel in &mut px {
                            pixel[3] = 1.0;
                        }
                    }
                    if let Some(dst) = floats.get_mut(top..top + 8) {
                        dst[0..4].copy_from_slice(&px[0]);
                        dst[4..8].copy_from_slice(&px[1]);
                    }
                    if let Some(dst) = floats.get_mut(bot..bot + 8) {
                        dst[0..4].copy_from_slice(&px[2]);
                        dst[4..8].copy_from_slice(&px[3]);
                    }
                }
                if write_depth {
                    if let Some(buf) = depth.as_mut() {
                        let idx = py0 as usize * width + px0 as usize;
                        for (offset, z) in [
                            (0usize, zs[0]),
                            (1, zs[1]),
                            (width, zs[2]),
                            (width + 1, zs[3]),
                        ] {
                            if let Some(slot) = buf.get_mut(idx + offset) {
                                *slot = z;
                            }
                        }
                    }
                }
                continue;
            }
            for (li, z) in zs.iter().enumerate() {
                if qm & (1 << li) == 0 {
                    continue;
                }
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                    continue;
                }
                let idx = py as usize * width + px as usize;
                let src = [
                    lane_of(sr, li),
                    lane_of(sg, li),
                    lane_of(sb, li),
                    lane_of(sa, li),
                ];
                store_f32_pixel(floats, idx * 4, src, additive, force);
                if write_depth {
                    if let Some(buf) = depth.as_mut() {
                        if let Some(slot) = buf.get_mut(idx) {
                            *slot = *z;
                        }
                    }
                }
            }
        }
    }

    /// `Rgba32F` VRS flush: broadcasts each quad centre to its covered pixels and writes
    /// full-resolution depth, adding the destination for additive blends. The opaque and
    /// additive loops are separate monomorphizations so the inner row stores stay branch-free.
    #[inline(never)]
    pub(super) fn flush_vrs_f32<const ADDITIVE: bool>(&mut self) {
        let ctx = self.ctx;
        let force = ctx.force_opaque_alpha;
        let write_depth = self.flush_write_depth;
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        #[cfg(test)]
        {
            self.f32_fast_flushes += 1;
        }
        let batch = &*self.batch;
        let n = batch.vrs_quads.min(VRS_QUADS);
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let Some(Some(ColorPlane::Rgba32F(floats))) = colors.get_mut(0) else {
            return;
        };
        let floats = floats.as_mut_slice();
        let mut depth_slice: Option<&mut [f32]> = if write_depth {
            depth.as_deref_mut()
        } else {
            None
        };
        let alpha_mask = if ADDITIVE && force {
            Lane4::from_bits([0, 0, 0, u32::MAX])
        } else {
            Lane4::zero()
        };
        let alpha_one = Lane4::from_bits([0, 0, 0, 1.0f32.to_bits()]);
        if n == 0 {
            return;
        }
        let alpha0 = if force {
            Lane4::splat_f32(1.0)
        } else {
            batch.outs[0][3].0[0]
        };
        let mut colors = Lane4::transpose4([
            batch.outs[0][0].0[0],
            batch.outs[0][1].0[0],
            batch.outs[0][2].0[0],
            alpha0,
        ]);
        for q in 0..n {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            if lane == 0 && q != 0 {
                let alpha = if force {
                    Lane4::splat_f32(1.0)
                } else {
                    batch.outs[0][3].0[slot]
                };
                colors = Lane4::transpose4([
                    batch.outs[0][0].0[slot],
                    batch.outs[0][1].0[slot],
                    batch.outs[0][2].0[slot],
                    alpha,
                ]);
            }
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let color = colors[lane];
            let zl = if write_depth {
                sanitize_depth_lane(batch.vrs_depth[q])
            } else {
                Lane4::zero()
            };
            let in_bounds =
                px0 >= 0 && py0 >= 0 && (px0 as usize) + 1 < width && (py0 as usize) + 1 < height;
            if m == 0xF && in_bounds {
                let base = py0 as usize * width + px0 as usize;
                if let Some(buf) = depth_slice.as_deref_mut() {
                    let zs = zl.to_f32s();
                    store_depth_row2(buf, base, zs[0], zs[1]);
                    store_depth_row2(buf, base + width, zs[2], zs[3]);
                }
                let top = base * 4;
                let bot = (base + width) * 4;
                if ADDITIVE {
                    add_f32_row_pair(floats, top, color, alpha_mask, alpha_one);
                    add_f32_row_pair(floats, bot, color, alpha_mask, alpha_one);
                } else {
                    let px = color.to_f32s();
                    store_f32_row_pair(floats, top, px);
                    store_f32_row_pair(floats, bot, px);
                }
                continue;
            }
            flush_vrs_f32_partial(
                batch,
                q,
                floats,
                depth_slice.as_deref_mut(),
                width,
                height,
                ADDITIVE,
                force,
            );
        }
    }
}
