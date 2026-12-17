// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::tile_walk_zless::{
    load_depth_quad_tile_interior, tri_row_ctx, tri_row_span, TriRowCtx, DISABLED_SPAN_CTX,
};
use super::*;

/// Clipped tile AABB size at which analytic row spans pay for their setup: four super-quads
/// across and four super-quad rows tall, so at least 16 super-quads are pruned.
const VRS_SPAN_MIN_W: i32 = 16;
const VRS_SPAN_MIN_H: i32 = 16;

/// True when the clipped tile box is large enough for analytic row spans to pay off.
#[inline(always)]
pub(super) fn vrs_use_row_spans(x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    x1 - x0 >= VRS_SPAN_MIN_W && y1 - y0 >= VRS_SPAN_MIN_H
}

type VrsFlatStageFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, usize, usize, &[f32]);

#[inline(never)]
fn vrs_flat_stage_a(r: &mut Raster<'_>, tri: &PreparedTri, start: usize, len: usize, src: &[f32]) {
    r.finish_vrs_stage_flat(tri, start, len, src);
}

#[inline(never)]
fn vrs_flat_stage_b(r: &mut Raster<'_>, tri: &PreparedTri, start: usize, len: usize, src: &[f32]) {
    r.finish_vrs_stage_flat(tri, start, len, src);
}

/// Distinct wrappers keep `wasm-opt` from inlining the flat stage into the common path.
const VRS_FLAT_STAGE: [VrsFlatStageFn; 2] = [vrs_flat_stage_a, vrs_flat_stage_b];

/// Loads one tile-local depth row of four pixels, clamped so the slice bounds check folds.
/// Callers only pass indices from interior 4x4 super-quads, where `idx + 3 < TILE_PIXELS`.
#[inline(always)]
fn load_depth_row(cache: &TileCache, idx: usize) -> Lane4 {
    let idx = idx.min(TILE_PIXELS - 4);
    let Some(&[a, b, c, d]) = cache.depth.get(idx..idx + 4) else {
        return Lane4::splat_f32(1.0);
    };
    Lane4::from_f32s(a, b, c, d)
}

/// Splits two adjacent depth rows into the left and right 2x2 quads, in `[TL, TR, BL, BR]`
/// lane order.
#[inline(always)]
fn split_depth_pair(top: Lane4, bot: Lane4) -> (Lane4, Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        (
            Lane4(i8x16_shuffle::<
                0,
                1,
                2,
                3,
                4,
                5,
                6,
                7,
                16,
                17,
                18,
                19,
                20,
                21,
                22,
                23,
            >(top.0, bot.0)),
            Lane4(i8x16_shuffle::<
                8,
                9,
                10,
                11,
                12,
                13,
                14,
                15,
                24,
                25,
                26,
                27,
                28,
                29,
                30,
                31,
            >(top.0, bot.0)),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let t = top.to_f32s();
        let b = bot.to_f32s();
        (
            Lane4::from_f32s(t[0], t[1], b[0], b[1]),
            Lane4::from_f32s(t[2], t[3], b[2], b[3]),
        )
    }
}

/// Loads the 2x2 depth quad at `(qx, qy)` from a tile cache with the row/column mask.
/// Matches `load_depth_quad`'s cache-present path for in-tile and edge quads alike.
#[inline(always)]
fn load_depth_quad_masked(cache: &TileCache, tile: Rect, qx: i32, qy: i32) -> Lane4 {
    let col = qx - tile.x;
    let row = qy - tile.y;
    let load = |dx: i32, dy: i32| {
        let c = ((col + dx) as usize) & (TILE_SIZE as usize - 1);
        let r = ((row + dy) as usize) & (TILE_SIZE as usize - 1);
        cache.depth[(r * TILE_STRIDE + c) & TILE_MASK]
    };
    Lane4::from_f32s(load(0, 0), load(1, 0), load(0, 1), load(1, 1))
}

/// Loads the four 2x2 depth quads of an interior 4x4 super-quad with four 16-byte row loads
/// instead of sixteen scalar loads. Interior super-quads lie wholly inside the 32x32 tile,
/// so `sx - tile.x` and `sy - tile.y` are both in `0..=28`.
#[inline(always)]
fn load_depth_superquad_interior(cache: &TileCache, tile: Rect, sx: i32, sy: i32) -> [Lane4; 4] {
    let base = ((sy - tile.y) as usize * TILE_STRIDE + (sx - tile.x) as usize)
        .min(TILE_PIXELS - 4 - 3 * TILE_STRIDE);
    let row0 = load_depth_row(cache, base);
    let row1 = load_depth_row(cache, base + TILE_STRIDE);
    let row2 = load_depth_row(cache, base + 2 * TILE_STRIDE);
    let row3 = load_depth_row(cache, base + 3 * TILE_STRIDE);
    let (q0, q1) = split_depth_pair(row0, row1);
    let (q2, q3) = split_depth_pair(row2, row3);
    [q0, q1, q2, q3]
}

/// Broadcasts each 32-bit lane of a `Lane4` to all four lanes, using byte shuffles so
/// LLVM keeps the wide load instead of folding back into scalar splat loads.
#[inline(always)]
fn splat_f32_lane0(v: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i8x16_shuffle::<
            0,
            1,
            2,
            3,
            0,
            1,
            2,
            3,
            0,
            1,
            2,
            3,
            0,
            1,
            2,
            3,
        >(v.0, v.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::splat_f32(v.to_f32s()[0])
    }
}

/// Broadcasts lane 1 of a `Lane4` to all four lanes.
#[inline(always)]
fn splat_f32_lane1(v: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i8x16_shuffle::<
            4,
            5,
            6,
            7,
            4,
            5,
            6,
            7,
            4,
            5,
            6,
            7,
            4,
            5,
            6,
            7,
        >(v.0, v.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::splat_f32(v.to_f32s()[1])
    }
}

/// Broadcasts lane 2 of a `Lane4` to all four lanes.
#[inline(always)]
fn splat_f32_lane2(v: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i8x16_shuffle::<
            8,
            9,
            10,
            11,
            8,
            9,
            10,
            11,
            8,
            9,
            10,
            11,
            8,
            9,
            10,
            11,
        >(v.0, v.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::splat_f32(v.to_f32s()[2])
    }
}

/// Broadcasts lane 3 of a `Lane4` to all four lanes.
#[inline(always)]
fn splat_f32_lane3(v: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i8x16_shuffle::<
            12,
            13,
            14,
            15,
            12,
            13,
            14,
            15,
            12,
            13,
            14,
            15,
            12,
            13,
            14,
            15,
        >(v.0, v.0))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::splat_f32(v.to_f32s()[3])
    }
}

/// Stores one VRS stage lane value into a slot, blending when `KEEP` is set.
#[inline(always)]
fn store_vrs_stage_lane<const KEEP: bool>(dst: &mut Lane4, val: Lane4, keep: Lane4) {
    *dst = if KEEP {
        Lane4::select(keep, val, *dst)
    } else {
        val
    };
}

/// Writes interleaved `(a, d1, d2)` varying triples into one VRS stage slot. Four triples
/// (12 floats) are read as three 16-byte loads, cutting one bounds check per varying.
#[inline(always)]
fn write_vrs_stage_slot<const KEEP: bool>(
    src: &[f32],
    fs_in: &mut [Lane16],
    slot: usize,
    pw1: Lane4,
    pw2: Lane4,
    keep: Lane4,
) {
    let n = (src.len() / 3).min(fs_in.len());
    let Some(src) = src.get(..n * 3) else {
        return;
    };
    let Some(fs_in) = fs_in.get_mut(..n) else {
        return;
    };
    let blocks = n / 4;
    let (head, tail) = src.split_at(blocks * 12);
    let (fs_head, fs_tail) = fs_in.split_at_mut(blocks * 4);
    for (chunk, outs) in head.chunks_exact(12).zip(fs_head.chunks_exact_mut(4)) {
        let &[a0, d10, d20, a1, d11, d21, a2, d12, d22, a3, d13, d23] = chunk else {
            continue;
        };
        let l0 = Lane4::from_f32s(a0, d10, d20, a1);
        let l1 = Lane4::from_f32s(d11, d21, a2, d12);
        let l2 = Lane4::from_f32s(d22, a3, d13, d23);
        let vals = [
            splat_f32_lane0(l0)
                .add(splat_f32_lane1(l0).mul(pw1))
                .add(splat_f32_lane2(l0).mul(pw2)),
            splat_f32_lane3(l0)
                .add(splat_f32_lane0(l1).mul(pw1))
                .add(splat_f32_lane1(l1).mul(pw2)),
            splat_f32_lane2(l1)
                .add(splat_f32_lane3(l1).mul(pw1))
                .add(splat_f32_lane0(l2).mul(pw2)),
            splat_f32_lane1(l2)
                .add(splat_f32_lane2(l2).mul(pw1))
                .add(splat_f32_lane3(l2).mul(pw2)),
        ];
        let [o0, o1, o2, o3] = outs else {
            continue;
        };
        store_vrs_stage_lane::<KEEP>(&mut o0.0[slot], vals[0], keep);
        store_vrs_stage_lane::<KEEP>(&mut o1.0[slot], vals[1], keep);
        store_vrs_stage_lane::<KEEP>(&mut o2.0[slot], vals[2], keep);
        store_vrs_stage_lane::<KEEP>(&mut o3.0[slot], vals[3], keep);
    }
    for (v, out) in tail.chunks_exact(3).zip(fs_tail.iter_mut()) {
        let [a, d1, d2] = v else {
            continue;
        };
        let val = Lane4::splat_f32(*a)
            .add(Lane4::splat_f32(*d1).mul(pw1))
            .add(Lane4::splat_f32(*d2).mul(pw2));
        store_vrs_stage_lane::<KEEP>(&mut out.0[slot], val, keep);
    }
}

impl<'a> Raster<'a> {
    /// Covered interior super-quad with depth and SIMD early-Z: every sub-quad is inside the
    /// triangle box, so coverage is fixed and the four sub-quads share two row edge terms.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vrs_eval_superquad_covered<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        lane_count: usize,
    ) -> bool {
        let Some(cache) = self.cache.as_deref() else {
            return self.vrs_eval_superquad_no_cache(
                tri,
                sx,
                sy,
                sx,
                sy,
                sx,
                sy,
                1 | 2 | 4 | 8 | 64,
                lane_count,
                LEQUAL,
            );
        };
        let tile = *self.tile;
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let mut any_ok = false;
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let inv_area = self.consts.inv_area;
        let zc = self.consts.zc;
        let xs_l = quad_xs(sx, &self.zless);
        let xs_r = quad_xs(sx + 2, &self.zless);
        let ys_t = quad_ys(sy, &self.zless);
        let ys_b = quad_ys(sy + 2, &self.zless);
        let eb0 = self.consts.eb[0];
        let ec0 = self.consts.ec[0];
        let row0_t = eb0.mul(ys_t).add(ec0);
        let row0_b = eb0.mul(ys_b).add(ec0);
        let eb2 = self.consts.eb[2];
        let ec2 = self.consts.ec[2];
        let row2_t = eb2.mul(ys_t).add(ec2);
        let row2_b = eb2.mul(ys_b).add(ec2);
        let [d0, d1, d2, d3] = load_depth_superquad_interior(cache, tile, sx, sy);
        let tile_y = tile.y;
        let mut rows = self.batch.vrs_rows;
        for lane in 0..lane_count {
            #[cfg(test)]
            {
                self.vrs_sub_quads += 1;
            }
            let odd_x = lane & 1 != 0;
            let bot_y = lane & 2 != 0;
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            let xs = if odd_x { xs_r } else { xs_l };
            let ey0 = if bot_y { row0_b } else { row0_t };
            let ey2 = if bot_y { row2_b } else { row2_t };
            let e0 = xs.mul(ea0).add(ey0);
            let e2 = xs.mul(ea2).add(ey2);
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            let w1s = w1.to_f32s();
            let c1c = (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25;
            let w2s = w2.to_f32s();
            let c2c = (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25;
            let z = interp_depth_lane(&zc, w1, w2, bias);
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let zl = sanitize_depth_lane(z);
            let cur = if bot_y {
                if odd_x {
                    d3
                } else {
                    d2
                }
            } else if odd_x {
                d1
            } else {
                d0
            };
            let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
            let ok_bits = pass.bitmask();
            self.batch.vrs_mask[at] = 0x0F | ((ok_bits as u16 & 0xFF) << 8);
            if ok_bits != 0 {
                rows |= quad_row_mask(qy, tile_y, ok_bits);
                any_ok = true;
            }
            let lane_slot = lane & 3;
            self.batch.vrs_c1[lane_slot] = c1c;
            self.batch.vrs_c2[lane_slot] = c2c;
        }
        self.batch.vrs_rows = rows;
        any_ok
    }

    /// Evaluates the four 2x2 sub-quads of one 4x4 super-quad into its VRS batch slots.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vrs_eval_superquad<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        flags: u32,
        lane_count: usize,
    ) -> bool {
        // Bit 0 covered, bit 1 needs_z, bit 2 has_pixel_test, bit 3 simd_z, bit 5 front,
        // bit 6 interior (every sub-quad lies inside the clipped box).
        let covered = flags & 1 != 0;
        let needs_z = flags & 2 != 0;
        let has_pixel_test = flags & 4 != 0;
        let simd_z = flags & 8 != 0;
        let front = flags & 32 != 0;
        let interior = flags & 64 != 0;
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let scalar_test = has_pixel_test && !simd_z;
        let mut any_ok = false;
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let eb0 = self.consts.eb[0];
        let eb2 = self.consts.eb[2];
        let ec0 = self.consts.ec[0];
        let ec2 = self.consts.ec[2];
        let inv_area = self.consts.inv_area;
        let zc = if needs_z {
            self.consts.zc
        } else {
            [Lane4::zero(); 3]
        };
        let (ea1, eb1, ec1, eth0, eth1, eth2) = if covered {
            let zero = Lane4::zero();
            (zero, zero, zero, zero, zero, zero)
        } else {
            (
                self.consts.ea[1],
                self.consts.eb[1],
                self.consts.ec[1],
                self.consts.eth[0],
                self.consts.eth[1],
                self.consts.eth[2],
            )
        };
        let Some(cache) = self.cache.as_deref() else {
            return self.vrs_eval_superquad_no_cache(
                tri, sx, sy, x0, y0, x1, y1, flags, lane_count, LEQUAL,
            );
        };
        let tile = *self.tile;
        let use_simd_depth = has_pixel_test && !scalar_test;
        let tile_y = tile.y;
        let mut rows = self.batch.vrs_rows;
        for lane in 0..lane_count {
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            #[cfg(test)]
            {
                self.vrs_sub_quads += 1;
            }
            let xs = quad_xs(qx, &self.zless);
            let ys = quad_ys(qy, &self.zless);
            let e0 = xs.mul(ea0).add(eb0.mul(ys).add(ec0));
            let e2 = xs.mul(ea2).add(eb2.mul(ys).add(ec2));
            let mut cov_bits = if covered {
                0xF
            } else {
                let e1 = xs.mul(ea1).add(eb1.mul(ys).add(ec1));
                e0.ge(eth0).and(e1.ge(eth1)).and(e2.ge(eth2)).bitmask()
            };
            if cov_bits != 0 && !interior {
                if qx < x0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= x1 {
                    cov_bits &= !0b1010;
                }
                if qy < y0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= y1 {
                    cov_bits &= !0b1100;
                }
            }
            // Helper lanes (`cov_bits == 0`) keep the quad centre so the coarse derivative stencil
            // stays affine; partially covered quads sample a covered pixel to avoid extrapolating
            // curved normals outside thin triangles.
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            let w1s = w1.to_f32s();
            let w2s = w2.to_f32s();
            let (c1c, c2c) = if cov_bits == 0xF || cov_bits == 0 {
                (
                    (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25,
                    (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25,
                )
            } else {
                match (cov_bits.trailing_zeros() as usize) & 3 {
                    0 => (w1s[0], w2s[0]),
                    1 => (w1s[1], w2s[1]),
                    2 => (w1s[2], w2s[2]),
                    _ => (w1s[3], w2s[3]),
                }
            };
            let z = if needs_z {
                interp_depth_lane(&zc, w1, w2, bias)
            } else {
                Lane4::zero()
            };
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let ok_bits = if use_simd_depth && cov_bits != 0 {
                let zl = sanitize_depth_lane(z);
                let cur = if interior {
                    let col = (qx - tile.x) as usize;
                    let row = (qy - tile.y) as usize;
                    load_depth_quad_tile_interior(cache, row * TILE_STRIDE + col)
                } else {
                    load_depth_quad_masked(cache, tile, qx, qy)
                };
                let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                cov_bits & pass.bitmask()
            } else {
                cov_bits
            };
            self.batch.vrs_mask[at] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
            if ok_bits != 0 {
                rows |= quad_row_mask(qy, tile_y, ok_bits);
            }
            if !scalar_test && ok_bits != 0 {
                any_ok = true;
            }
            let lane_slot = lane & 3;
            self.batch.vrs_c1[lane_slot] = c1c;
            self.batch.vrs_c2[lane_slot] = c2c;
        }
        self.batch.vrs_rows = rows;
        if scalar_test {
            any_ok |= self.vrs_sub_scalar_tests(q, lane_count, front);
        }
        any_ok
    }

    /// Cold evaluator for a coarse VRS super-quad without a tile cache: reads depth through
    /// the per-quad loader and dispatches the depth compare at runtime.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn vrs_eval_superquad_no_cache(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        flags: u32,
        lane_count: usize,
        lequal: bool,
    ) -> bool {
        let covered = flags & 1 != 0;
        let needs_z = flags & 2 != 0;
        let has_pixel_test = flags & 4 != 0;
        let simd_z = flags & 8 != 0;
        let front = flags & 32 != 0;
        let interior = flags & 64 != 0;
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let scalar_test = has_pixel_test && !simd_z;
        let mut any_ok = false;
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let eb0 = self.consts.eb[0];
        let eb2 = self.consts.eb[2];
        let ec0 = self.consts.ec[0];
        let ec2 = self.consts.ec[2];
        let inv_area = self.consts.inv_area;
        for lane in 0..lane_count {
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            #[cfg(test)]
            {
                self.vrs_sub_quads += 1;
            }
            let xs = quad_xs(qx, &self.zless);
            let ys = quad_ys(qy, &self.zless);
            let e0 = xs.mul(ea0).add(eb0.mul(ys).add(ec0));
            let e2 = xs.mul(ea2).add(eb2.mul(ys).add(ec2));
            let mut cov_bits = if covered {
                0xF
            } else {
                let e1 = xs
                    .mul(self.consts.ea[1])
                    .add(self.consts.eb[1].mul(ys).add(self.consts.ec[1]));
                e0.ge(self.consts.eth[0])
                    .and(e1.ge(self.consts.eth[1]))
                    .and(e2.ge(self.consts.eth[2]))
                    .bitmask()
            };
            if cov_bits != 0 && !interior {
                if qx < x0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= x1 {
                    cov_bits &= !0b1010;
                }
                if qy < y0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= y1 {
                    cov_bits &= !0b1100;
                }
            }
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            let w1s = w1.to_f32s();
            let w2s = w2.to_f32s();
            let (c1c, c2c) = if cov_bits == 0xF || cov_bits == 0 {
                (
                    (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25,
                    (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25,
                )
            } else {
                match (cov_bits.trailing_zeros() as usize) & 3 {
                    0 => (w1s[0], w2s[0]),
                    1 => (w1s[1], w2s[1]),
                    2 => (w1s[2], w2s[2]),
                    _ => (w1s[3], w2s[3]),
                }
            };
            let z = if needs_z {
                interp_depth_lane(&self.consts.zc, w1, w2, bias)
            } else {
                Lane4::zero()
            };
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let ok_bits = if !scalar_test && cov_bits != 0 && has_pixel_test {
                let zl = sanitize_depth_lane(z);
                let cur = self.load_depth_quad_interior(qx, qy);
                let pass = if lequal { zl.le(cur) } else { zl.lt(cur) };
                cov_bits & pass.bitmask()
            } else {
                cov_bits
            };
            self.batch.vrs_mask[at] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
            if ok_bits != 0 {
                self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, ok_bits);
            }
            if !scalar_test && ok_bits != 0 {
                any_ok = true;
            }
            self.batch.vrs_c1[lane & 3] = c1c;
            self.batch.vrs_c2[lane & 3] = c2c;
        }
        if scalar_test {
            any_ok |= self.vrs_sub_scalar_tests(q, lane_count, front);
        }
        any_ok
    }

    /// Scalar early-Z pass over a coarse-VRS group when SIMD depth cannot run.
    #[cold]
    #[inline(never)]
    pub(super) fn vrs_sub_scalar_tests(
        &mut self,
        q: usize,
        lane_count: usize,
        front: bool,
    ) -> bool {
        let mut any_ok = false;
        for lane in 0..lane_count {
            let at = (q + lane) & (VRS_QUADS - 1);
            let pair = self.batch.vrs_mask[at];
            let cov = u32::from(pair & 0xFF);
            let ok = if cov != 0 {
                let [qx, qy] = unpack_vrs_origin(self.batch.vrs_pos[at]);
                let zs = self.batch.vrs_depth[at].to_f32s();
                self.vrs_sub_scalar_test(qx, qy, cov, zs[0], zs[1], zs[2], zs[3], front)
            } else {
                0
            };
            self.batch.vrs_mask[at] = (pair & 0xFF) | ((ok as u16 & 0xFF) << 8);
            if ok != 0 {
                any_ok = true;
            }
        }
        any_ok
    }

    /// True when any queued VRS quad starts at one of a 4x4 super-quad's four sub-quad origins.
    #[inline(always)]
    pub(super) fn vrs_has_superquad(&self, sx: i32, sy: i32) -> bool {
        let queued = self.batch.vrs_quads.min(VRS_QUADS);
        let (sx1, sy1) = (sx + 2, sy + 2);
        self.batch.vrs_pos[..queued].iter().any(|&p| {
            let [x, y] = unpack_vrs_origin(p);
            (x == sx || x == sx1) && (y == sy || y == sy1)
        })
    }

    /// Coarse VRS coverage: walks 4x4 super-quads, runs full-resolution edges and early-Z on
    /// the four 2x2 sub-quads, and pushes all four centres into one `Lane4` group so an
    /// implicit texture LOD sees 2-pixel lane spacing. Empty super-quads are skipped whole.
    #[inline(never)]
    pub(super) fn tile_tri_vrs_coarse(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let front = tri.front_facing;
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let needs_z =
            self.ctx.needs_depth || self.ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        let has_pixel_test = self.ctx.has_pixel_test;
        let simd_z = self.cache.is_some()
            && self.ctx.has_depth
            && self.ctx.state.depth.test_enabled
            && !self.ctx.state.stencil.enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let lequal = self.lequal;
        // A box whose four corner samples all pass every fill rule needs no per-sub-quad
        // edge compare: coverage is the bounds mask alone.
        let edges = tri.edges();
        self.consts.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.consts.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.consts.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.consts.eth = edge_thresholds(&edges);
        self.consts.zc = tri_lane(tri.z);
        self.consts.inv_area = Lane4::splat_f32(tri.inv_area);
        let covered = box_interior(tri, x0, y0, x1, y1);
        let flags = u32::from(covered)
            | (u32::from(needs_z) << 1)
            | (u32::from(has_pixel_test) << 2)
            | (u32::from(simd_z) << 3)
            | (u32::from(front) << 5);
        // A covered, untested, affine draw needs no sub-quad edge or weight math: the
        // varying value is a plane in the super-quad centre coordinates.
        let direct_affine = covered && !needs_z && !has_pixel_test && tri.inv_inv_w > 0.0;
        #[cfg(test)]
        let direct_affine = direct_affine && !self.force_vrs_generic;
        if direct_affine {
            if self.batch.vrs_quads > 0 || self.batch.multi_tri {
                self.flush();
            }
            if stride != 0 {
                let scale = tri.inv_area * tri.inv_inv_w;
                let Batch {
                    affine_base,
                    affine_dx,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                    let [a, d1, d2] = v else { continue };
                    let s1 = *d1 * scale;
                    let s2 = *d2 * scale;
                    affine_dx[i] = s1 * edges[2].a + s2 * edges[0].a;
                    affine_dy[i] = s1 * edges[2].b + s2 * edges[0].b;
                    affine_base[i] = *a + s1 * edges[2].c + s2 * edges[0].c;
                }
            }
        }
        // Runtime-derived 4 keeps the sub-quad loop rolled instead of unrolling.
        let lane_count = 4usize.min(self.ctx.vary_stride.wrapping_add(4));
        let skip_blocks = self.hiz_skip_mask_any(tri);
        let x_start = x0 & !3;
        let use_spans = !covered && vrs_use_row_spans(x0, y0, x1, y1);
        let ctx_owned;
        let ctx: &TriRowCtx = if use_spans {
            ctx_owned = tri_row_ctx(tri, x0, y0, x1, y1);
            &ctx_owned
        } else {
            &DISABLED_SPAN_CTX
        };
        let mut sy = y0 & !3;
        while sy < y1 {
            let (span_x0, span_x1, full_x0, full_x1) = if !use_spans {
                (x_start, x1, 0, 0)
            } else {
                let packed = tri_row_span(ctx, sy, 3, x_start, 4);
                let span_x0 = x_start + (packed as u16 as i32);
                let span_x1 = x_start + ((packed >> 16) as u16 as i32);
                if span_x0 >= span_x1 {
                    sy += 4;
                    continue;
                }
                (
                    span_x0,
                    span_x1,
                    x_start + ((packed >> 32) as u16 as i32),
                    x_start + ((packed >> 48) as u16 as i32),
                )
            };
            if direct_affine && stride != 0 {
                let y_top = sy as f32 + 1.0;
                let y_bot = sy as f32 + 3.0;
                let Batch {
                    affine_row,
                    affine_base,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for i in 0..stride {
                    let top = affine_base[i] + affine_dy[i] * y_top;
                    let bot = affine_base[i] + affine_dy[i] * y_bot;
                    affine_row[i] = Lane4::from_f32s(top, top, bot, bot);
                }
            }
            let mut sx = span_x0;
            while sx < span_x1 {
                // An 8x8 block holds four super-quads, and a 4-pixel-aligned super-quad lies
                // inside one block, so a rejected block skips the whole group.
                if skip_blocks != 0 {
                    let lx = sx - tile.x;
                    let ly = sy - tile.y;
                    if lx >= 0
                        && ly >= 0
                        && (lx & 3) == 0
                        && (ly & 3) == 0
                        && skip_blocks & (1 << hiz_block(sx, sy, tile)) != 0
                    {
                        #[cfg(test)]
                        if let Some(cache) = self.cache.as_mut() {
                            cache.hiz_skips += 1;
                        }
                        sx += 4;
                        continue;
                    }
                }
                // The four sub-quads must share one `Lane4`, so flush before starting a group
                // when order or front-facing changed rather than between its lanes.
                let pending = self.batch.vrs_quads;
                if pending > 0
                    && (pending + 4 > VRS_QUADS
                        || front != self.batch.front
                        || (self.batch.multi_tri && self.vrs_has_superquad(sx, sy)))
                {
                    self.flush();
                }
                let interior = sx >= x0 && sx + 4 <= x1 && sy >= y0 && sy + 4 <= y1;
                if direct_affine && interior {
                    let mut q = self.batch.vrs_quads;
                    if q + 4 > VRS_QUADS {
                        self.flush();
                        q = 0;
                    }
                    if q == 0 {
                        self.batch.front = front;
                    }
                    let slot = (q >> 2) & QUAD_MASK;
                    let xs_centers = Lane4::from_f32s(
                        (sx + 1) as f32,
                        (sx + 3) as f32,
                        (sx + 1) as f32,
                        (sx + 3) as f32,
                    );
                    {
                        let Batch {
                            fs_in,
                            vrs_pos,
                            vrs_mask,
                            affine_row,
                            affine_dx,
                            cov,
                            early_ok,
                            ..
                        } = &mut *self.batch;
                        for lane in 0..4 {
                            let qx = sx + ((lane as i32 & 1) << 1);
                            let qy = sy + ((lane as i32 >> 1) << 1);
                            let at = (q + lane) & (VRS_QUADS - 1);
                            vrs_pos[at] = pack_vrs_origin(qx, qy);
                            vrs_mask[at] = 0x0F0F;
                        }
                        let bits = 0xFu32 << q;
                        *cov |= bits;
                        *early_ok |= bits;
                        if stride != 0 {
                            for i in 0..stride {
                                let dx = Lane4::splat_f32(affine_dx[i]);
                                let row_base = affine_row[i];
                                let Some(out) = fs_in.get_mut(i) else {
                                    continue;
                                };
                                out.0[slot] = row_base.add(dx.mul(xs_centers));
                            }
                        }
                    }
                    self.batch.vrs_quads = q + 4;
                    self.batch.vrs_rows |=
                        quad_row_mask(sy, tile.y, 0xF) | quad_row_mask(sy + 2, tile.y, 0xF);
                    #[cfg(test)]
                    {
                        self.vrs_quads_pushed += 4;
                        self.vrs_sub_quads += lane_count;
                        self.direct_affine_quads += 4;
                    }
                    if self.batch.vrs_quads == VRS_QUADS {
                        self.flush();
                    }
                    sx += 4;
                    continue;
                }
                let flags = flags | (u32::from(interior) << 6);
                let full_sq = interior && full_x0 < full_x1 && sx >= full_x0 && sx < full_x1;
                let flags = if full_sq { flags | 1 } else { flags };
                let code = usize::from(lequal);
                let any_ok = if flags & 1 != 0 && interior && needs_z && has_pixel_test && simd_z {
                    VRS_EVAL_COVERED[code](self, tri, sx, sy, lane_count)
                } else {
                    VRS_EVAL[code](self, tri, sx, sy, x0, y0, x1, y1, flags, lane_count)
                };
                if !any_ok {
                    sx += 4;
                    continue;
                }
                let bc1 = Lane4::from_f32s(
                    self.batch.vrs_c1[0],
                    self.batch.vrs_c1[1],
                    self.batch.vrs_c1[2],
                    self.batch.vrs_c1[3],
                );
                let bc2 = Lane4::from_f32s(
                    self.batch.vrs_c2[0],
                    self.batch.vrs_c2[1],
                    self.batch.vrs_c2[2],
                    self.batch.vrs_c2[3],
                );
                self.push_vrs_group(tri, bc1, bc2, src);
                sx += 4;
            }
            sy += 4;
        }
    }

    /// Scalar early-Z fallback for one coarse-VRS sub-quad when SIMD depth cannot run.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vrs_sub_scalar_test(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        z0: f32,
        z1: f32,
        z2: f32,
        z3: f32,
        front: bool,
    ) -> u32 {
        let mut ok_bits = 0u32;
        if cov_bits & 1 != 0 && self.test_px_cache(qx, qy, sanitize_depth(z0), front) {
            ok_bits |= 1;
        }
        if cov_bits & 2 != 0 && self.test_px_cache(qx + 1, qy, sanitize_depth(z1), front) {
            ok_bits |= 2;
        }
        if cov_bits & 4 != 0 && self.test_px_cache(qx, qy + 1, sanitize_depth(z2), front) {
            ok_bits |= 4;
        }
        if cov_bits & 8 != 0 && self.test_px_cache(qx + 1, qy + 1, sanitize_depth(z3), front) {
            ok_bits |= 8;
        }
        ok_bits
    }

    /// Average of the four lanes of a full VRS quad in scalar left-to-right order, so the
    /// centre barycentrics stay bit-identical to the scalar reference.
    #[inline(always)]
    fn quad_center_lane(w: Lane4) -> f32 {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{
                f32x4_add, f32x4_extract_lane, f32x4_mul, f32x4_splat, i32x4_shuffle,
            };
            let s = f32x4_add(w.0, i32x4_shuffle::<1, 1, 1, 1>(w.0, w.0));
            let s = f32x4_add(s, i32x4_shuffle::<2, 2, 2, 2>(w.0, w.0));
            let s = f32x4_add(s, i32x4_shuffle::<3, 3, 3, 3>(w.0, w.0));
            f32x4_extract_lane::<0>(f32x4_mul(s, f32x4_splat(0.25)))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let v = w.to_f32s();
            (((v[0] + v[1]) + v[2]) + v[3]) * 0.25
        }
    }

    /// Flushes staged 2x2 VRS quads into their shared `Lane4` slot with one vector
    /// interpolation per varying and one reciprocal divide. Partial slots preserve lanes
    /// written by an earlier triangle.
    #[inline(never)]
    pub(super) fn finish_vrs_stage(&mut self, tri: &PreparedTri, src: &[f32]) {
        let len = self.batch.vrs_stage_len;
        if len == 0 {
            return;
        }
        if self.ctx.flat_mask != 0 {
            let start = self.batch.vrs_stage_start;
            VRS_FLAT_STAGE[usize::from(tri.front_facing)](self, tri, start, len, src);
            return;
        }
        let start = self.batch.vrs_stage_start;
        let slot = (start >> 2) & QUAD_MASK;
        let lo = start & 3;
        let hi = lo + len;
        let c1 = self.batch.vrs_stage_c1;
        let c2 = self.batch.vrs_stage_c2;
        let bc1 = Lane4::from_f32s(c1[0], c1[1], c1[2], c1[3]);
        let bc2 = Lane4::from_f32s(c2[0], c2[1], c2[2], c2[3]);
        let inv_inv_w_const = tri.inv_inv_w;
        let fast = if inv_inv_w_const > 0.0 {
            let inf = Lane4::splat_f32(f32::INFINITY);
            if bc1.add(bc2).abs().lt(inf).mask_all() {
                let inv_inv_w = Lane4::splat_f32(inv_inv_w_const);
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w)))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2) = match fast {
            Some(pair) => pair,
            None => {
                let iw = tri.inv_w;
                let raw_inv_w = Lane4::splat_f32(iw[0])
                    .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                    .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
                // Non-positive reciprocals clamp, while NaN keeps its lane as the scalar check
                // did.
                let inv_w = Lane4::select(
                    raw_inv_w.le(Lane4::zero()),
                    Lane4::splat_f32(f32::MIN_POSITIVE),
                    raw_inv_w,
                );
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
            }
        };
        let zt = tri.z;
        let depth = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.vrs_stage_len = 0;
        if lo == 0 && len == 4 {
            write_vrs_stage_slot::<false>(
                src,
                &mut self.batch.fs_in,
                slot,
                pw1,
                pw2,
                Lane4::zero(),
            );
            self.batch.depth[slot] = depth;
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        write_vrs_stage_slot::<true>(src, &mut self.batch.fs_in, slot, pw1, pw2, keep);
        self.batch.depth[slot] = Lane4::select(keep, depth, self.batch.depth[slot]);
    }

    /// Flat-slot sibling of `finish_vrs_stage`: flat varyings write their constant directly
    /// instead of multiplying zero gradients by the barycentric weights.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn finish_vrs_stage_flat(&mut self, tri: &PreparedTri, start: usize, len: usize, src: &[f32]) {
        let slot = (start >> 2) & QUAD_MASK;
        let lo = start & 3;
        let hi = lo + len;
        let c1 = self.batch.vrs_stage_c1;
        let c2 = self.batch.vrs_stage_c2;
        let bc1 = Lane4::from_f32s(c1[0], c1[1], c1[2], c1[3]);
        let bc2 = Lane4::from_f32s(c2[0], c2[1], c2[2], c2[3]);
        let inv_inv_w_const = tri.inv_inv_w;
        let fast = if inv_inv_w_const > 0.0 {
            let inf = Lane4::splat_f32(f32::INFINITY);
            if bc1.add(bc2).abs().lt(inf).mask_all() {
                let inv_inv_w = Lane4::splat_f32(inv_inv_w_const);
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w)))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2) = match fast {
            Some(pair) => pair,
            None => {
                let iw = tri.inv_w;
                let raw_inv_w = Lane4::splat_f32(iw[0])
                    .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                    .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
                let inv_w = Lane4::select(
                    raw_inv_w.le(Lane4::zero()),
                    Lane4::splat_f32(f32::MIN_POSITIVE),
                    raw_inv_w,
                );
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
            }
        };
        let zt = tri.z;
        let depth = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.vrs_stage_len = 0;
        let flat_mask = self.ctx.flat_mask;
        let inf = Lane4::splat_f32(f32::INFINITY);
        let pw_finite = pw1.add(pw2).abs().lt(inf).mask_all();
        if lo == 0 && len == 4 {
            for (i, (v, out)) in src
                .chunks_exact(3)
                .zip(self.batch.fs_in.iter_mut())
                .enumerate()
            {
                let [a, d1, d2] = v else { continue };
                let flat_ok = pw_finite
                    && (flat_mask >> i) & 1 != 0
                    && *d1 == 0.0
                    && *d2 == 0.0
                    && a.is_finite()
                    && !(*a == 0.0 && a.is_sign_negative());
                out.0[slot] = if flat_ok {
                    Lane4::splat_f32(*a)
                } else {
                    Lane4::splat_f32(*a)
                        .add(Lane4::splat_f32(*d1).mul(pw1))
                        .add(Lane4::splat_f32(*d2).mul(pw2))
                };
            }
            self.batch.depth[slot] = depth;
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        for (i, (v, out)) in src
            .chunks_exact(3)
            .zip(self.batch.fs_in.iter_mut())
            .enumerate()
        {
            let [a, d1, d2] = v else { continue };
            let flat_ok = pw_finite
                && (flat_mask >> i) & 1 != 0
                && *d1 == 0.0
                && *d2 == 0.0
                && a.is_finite()
                && !(*a == 0.0 && a.is_sign_negative());
            let val = if flat_ok {
                Lane4::splat_f32(*a)
            } else {
                Lane4::splat_f32(*a)
                    .add(Lane4::splat_f32(*d1).mul(pw1))
                    .add(Lane4::splat_f32(*d2).mul(pw2))
            };
            out.0[slot] = Lane4::select(keep, val, out.0[slot]);
        }
        self.batch.depth[slot] = Lane4::select(keep, depth, self.batch.depth[slot]);
    }

    /// Writes a triangle's flat varying values into the staged VRS slot, preserving lanes
    /// written by an earlier triangle in a partial slot.
    #[inline(never)]
    pub(super) fn write_vrs_flat_slot(&mut self, start: usize, len: usize, src: &[f32]) {
        let slot = (start >> 2) & QUAD_MASK;
        let lo = start & 3;
        let hi = lo + len;
        if lo == 0 && len == 4 {
            for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
                let [a, _, _] = v else { continue };
                out.0[slot] = Lane4::splat_f32(*a);
            }
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
            let [a, _, _] = v else { continue };
            let val = Lane4::splat_f32(*a);
            out.0[slot] = Lane4::select(keep, val, out.0[slot]);
        }
    }

    /// Flushes any staged 2x2 VRS quads for `tri` from the draw's varying arena.
    #[inline(always)]
    pub(super) fn finish_staged_vrs(&mut self, tri: &PreparedTri) {
        if self.batch.vrs_stage_len == 0 {
            return;
        }
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        if let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) {
            self.finish_vrs_stage(tri, src);
        }
    }

    /// Queues one 2x2 quad as a single centre sample in lane `q` of the 16-lane VRS batch.
    /// Coverage and depth stay full resolution: the four pixels and their own depths are
    /// recorded so the flush writes each one after the shader broadcasts the centre colour.
    /// Staging is inlined into the early-Z walk so a non-full quad pays no call spill.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_vrs_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        src: &[f32],
    ) {
        let q = self.batch.vrs_quads;
        debug_assert_eq!(
            self.batch.quads, 0,
            "a VRS batch must not hold per-quad slots"
        );
        if q == 0 {
            self.batch.front = tri.front_facing;
        }
        if q >= VRS_QUADS {
            return;
        }
        let lane = q & 3;
        debug_assert!(
            self.batch.vrs_stage_len == 0
                || (self.batch.vrs_stage_start & 3) + self.batch.vrs_stage_len == lane,
            "staged VRS lanes must stay aligned"
        );
        if self.batch.vrs_stage_len == 0 {
            self.batch.vrs_stage_start = q;
        }
        // Full-visibility quads shade at the centre; partial quads pick a visible pixel so thin
        // curved triangles do not extrapolate normals outside the triangle into specular spikes.
        let (c1, c2) = if ok_bits == 0xF {
            (Self::quad_center_lane(w1), Self::quad_center_lane(w2))
        } else {
            let w1s = w1.to_f32s();
            let w2s = w2.to_f32s();
            match (ok_bits.trailing_zeros() as usize) & 3 {
                0 => (w1s[0], w2s[0]),
                1 => (w1s[1], w2s[1]),
                2 => (w1s[2], w2s[2]),
                _ => (w1s[3], w2s[3]),
            }
        };
        self.batch.vrs_stage_c1[lane] = c1;
        self.batch.vrs_stage_c2[lane] = c2;
        self.batch.vrs_stage_len += 1;
        // `gl_FragCoord` is excluded by the VRS gate, so no per-quad builtin needs packing.
        self.batch.vrs_pos[q] = pack_vrs_origin(qx, qy);
        self.batch.vrs_mask[q] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
        self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, ok_bits);
        self.batch.vrs_depth[q] = z;
        self.batch.cov |= 1 << q;
        let next = q + 1;
        self.batch.vrs_quads = next;
        #[cfg(test)]
        {
            self.vrs_quads_pushed += 1;
        }
        if lane == 3 {
            self.finish_vrs_slot(tri, src, next == VRS_QUADS);
        }
    }

    /// Completes a staged four-lane VRS slot and flushes a full 16-quad batch, sharing one
    /// out-of-line call site for the inlined per-quad staging path.
    #[inline(never)]
    fn finish_vrs_slot(&mut self, tri: &PreparedTri, src: &[f32], full: bool) {
        self.finish_vrs_stage(tri, src);
        if full {
            self.flush();
        }
    }

    /// Queues one whole 4x4 super-quad as a single `Lane4` group, interpolating all four
    /// centres with one vector expression per varying instead of four scalar lane writes.
    #[inline(never)]
    pub(super) fn push_vrs_group(
        &mut self,
        tri: &PreparedTri,
        bc1: Lane4,
        bc2: Lane4,
        src: &[f32],
    ) {
        let q = self.batch.vrs_quads;
        debug_assert_eq!(
            self.batch.quads, 0,
            "a VRS batch must not hold per-quad slots"
        );
        if q + 4 > VRS_QUADS {
            return;
        }
        if q == 0 {
            self.batch.front = tri.front_facing;
        }
        let slot = (q >> 2) & QUAD_MASK;
        let inv_inv_w_const = tri.inv_inv_w;
        let fast = if inv_inv_w_const > 0.0 {
            let inf = Lane4::splat_f32(f32::INFINITY);
            if bc1.add(bc2).abs().lt(inf).mask_all() {
                let inv_inv_w = Lane4::splat_f32(inv_inv_w_const);
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w)))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2) = match fast {
            Some(pair) => pair,
            None => {
                let iw = tri.inv_w;
                let raw_inv_w = Lane4::splat_f32(iw[0])
                    .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                    .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
                // A non-positive reciprocal is clamped, while NaN keeps its own lane, as the
                // scalar `if inv_w <= 0.0` did.
                let inv_w = Lane4::select(
                    raw_inv_w.le(Lane4::zero()),
                    Lane4::splat_f32(f32::MIN_POSITIVE),
                    raw_inv_w,
                );
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
            }
        };
        for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
            let [a, d1, d2] = v else { continue };
            out.0[slot] = Lane4::splat_f32(*a)
                .add(Lane4::splat_f32(*d1).mul(pw1))
                .add(Lane4::splat_f32(*d2).mul(pw2));
        }
        let zt = tri.z;
        self.batch.depth[slot] = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.cov |= 0xF << (slot * 4);
        self.batch.early_ok |= 0xF << (slot * 4);
        self.batch.vrs_quads = q + 4;
        #[cfg(test)]
        {
            self.vrs_quads_pushed += 4;
        }
        if self.batch.vrs_quads == VRS_QUADS {
            self.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tile_walk_zless::tests::{prep_tri, walk_box};
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{BlendFactor, BlendState, DepthState};

    fn overlap_program(vec2: bool) -> CompiledProgram {
        let (vs, fs) = if vec2 {
            (
                r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#,
                r#"
precision highp float;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(abs(v_uv), 0.5, 1.0); }
"#,
            )
        } else {
            (
                r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#,
                r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(abs(v_color.rgb), v_color.a); }
"#,
            )
        };
        compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    fn clip_color(x: f32, y: f32, z: f32, color: [f32; 4]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..4].copy_from_slice(&color);
        v
    }

    fn clip_uv(x: f32, y: f32, z: f32, uv: [f32; 2]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..2].copy_from_slice(&uv);
        v
    }

    /// A triangle far larger than the viewport, so every tile's clipped box is inside it.
    fn big_tri_color(z: f32, color: [f32; 4]) -> [ClipVertex; 3] {
        [
            clip_color(-2.0, -2.0, z, color),
            clip_color(5.0, -2.0, z, color),
            clip_color(-2.0, 5.0, z, color),
        ]
    }

    fn big_tri_uv(z: f32, uv: [f32; 2]) -> [ClipVertex; 3] {
        [
            clip_uv(-2.0, -2.0, z, uv),
            clip_uv(5.0, -2.0, z, uv),
            clip_uv(-2.0, 5.0, z, uv),
        ]
    }

    fn render_overlap(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        vrs: bool,
    ) -> (RenderTarget, usize) {
        let mut t = RenderTarget::new(8, 6, true, true).expect("target");
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        raster.set_front_to_back_sort(false);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        (t, raster.vrs_quads_pushed)
    }

    fn overlap_state(blend: Option<BlendState>, depth_write: bool) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 6,
            },
            depth: DepthState {
                test_enabled: true,
                write_mask: depth_write,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            blend: blend.unwrap_or_default(),
            ..DrawState::default()
        }
    }

    #[test]
    pub(super) fn vrs_covered_read_only_depth_overlap_matches_exact() {
        let prog = overlap_program(false);
        let blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let st = overlap_state(Some(blend), false);
        let mut verts = Vec::new();
        verts.extend_from_slice(&big_tri_color(-0.5, [1.0, 0.0, 0.0, 0.5]));
        verts.extend_from_slice(&big_tri_color(0.5, [0.0, 0.0, 1.0, 0.5]));
        let (exact, exact_pushed) = render_overlap(&prog, &st, &verts, false);
        let (vrs, pushed) = render_overlap(&prog, &st, &verts, true);
        assert_eq!(exact_pushed, 0, "exact path must not queue VRS centres");
        assert!(
            pushed >= 20,
            "VRS covered path must queue both triangles' quads"
        );
        assert_eq!(
            exact.primary_rgba8(),
            vrs.primary_rgba8(),
            "read-only depth overlap changed blended color"
        );
        assert_eq!(exact.depth, vrs.depth, "read-only depth plane changed");
        let bytes = vrs.primary_rgba8().expect("rgba8");
        assert!(
            bytes.chunks_exact(4).all(|px| px[3] > 0),
            "both blended triangles must cover the viewport"
        );
    }

    #[test]
    pub(super) fn vrs_covered_depth_write_overlap_flushes_between_triangles() {
        let prog = overlap_program(false);
        let blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        for near_first in [false, true] {
            let st = overlap_state(Some(blend), true);
            let near = big_tri_color(-0.5, [1.0, 0.0, 0.0, 1.0]);
            let far = big_tri_color(0.5, [0.0, 1.0, 0.0, 1.0]);
            let mut verts = Vec::new();
            if near_first {
                verts.extend_from_slice(&near);
                verts.extend_from_slice(&far);
            } else {
                verts.extend_from_slice(&far);
                verts.extend_from_slice(&near);
            }
            let (exact, _) = render_overlap(&prog, &st, &verts, false);
            let (vrs, pushed) = render_overlap(&prog, &st, &verts, true);
            assert!(
                pushed >= 12,
                "VRS covered path must queue the nearer triangle's quads: {pushed}"
            );
            if !near_first {
                assert!(
                    pushed >= 20,
                    "far-first order must also queue the far triangle: {pushed}"
                );
            }
            assert_eq!(
                exact.primary_rgba8(),
                vrs.primary_rgba8(),
                "depth-write overlap near_first={near_first} color diverged"
            );
            assert_eq!(
                exact.depth, vrs.depth,
                "depth-write overlap near_first={near_first} depth diverged"
            );
            let bytes = vrs.primary_rgba8().expect("rgba8");
            assert!(
                bytes
                    .chunks_exact(4)
                    .all(|px| px.iter().zip([255, 0, 0, 255]).all(|(a, b)| *a == b)),
                "near red triangle must win near_first={near_first}"
            );
            let depth = vrs.depth.expect("depth plane");
            assert!(
                depth.iter().all(|&z| (z - 0.25).abs() < 1e-6),
                "near depth must win near_first={near_first}"
            );
        }
    }

    #[test]
    pub(super) fn vrs_covered_read_only_depth_overlap_vec2_matches_exact() {
        let prog = overlap_program(true);
        let blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let st = overlap_state(Some(blend), false);
        let mut verts = Vec::new();
        verts.extend_from_slice(&big_tri_uv(-0.5, [0.25, 0.5]));
        verts.extend_from_slice(&big_tri_uv(0.5, [0.75, 0.25]));
        let (exact, _) = render_overlap(&prog, &st, &verts, false);
        let (vrs, pushed) = render_overlap(&prog, &st, &verts, true);
        assert!(
            pushed >= 20,
            "VRS covered path must queue both triangles' quads"
        );
        assert_eq!(
            exact.primary_rgba8(),
            vrs.primary_rgba8(),
            "vec2 varying overlap changed blended color"
        );
        assert_eq!(exact.depth, vrs.depth, "vec2 varying overlap changed depth");
    }

    #[test]
    pub(super) fn small_clipped_triangles_take_fast_unclipped_aabb_walk() {
        assert!(!vrs_use_row_spans(0, 0, 12, 10));
        assert!(!vrs_use_row_spans(0, 0, 16, 15));
        assert!(!vrs_use_row_spans(0, 0, 15, 16));
        assert!(vrs_use_row_spans(0, 0, 16, 16));
        assert!(vrs_use_row_spans(0, 0, 32, 32));
        for (x0, y0, x1, y1) in [(0, 0, 12, 10), (4, 2, 16, 12), (0, 0, 10, 10)] {
            assert!(x1 - x0 <= 12 && y1 - y0 <= 10);
            let use_spans = vrs_use_row_spans(x0, y0, x1, y1);
            assert!(!use_spans);
            let tri = prep_tri(
                [x0 as f32, y0 as f32],
                [x1 as f32, y0 as f32],
                [x0 as f32, y1 as f32],
            );
            let (want, full) = walk_box(&tri, x0, y0, x1, y1, 4, 3, false);
            let (got, span) = walk_box(&tri, x0, y0, x1, y1, 4, 3, true);
            let (gated, gated_visits) = walk_box(&tri, x0, y0, x1, y1, 4, 3, use_spans);
            assert_eq!(got, want, "small clipped VRS box pixel diff");
            assert_eq!(gated, want, "gated small clipped VRS box pixel diff");
            assert_eq!(
                gated_visits, full,
                "small clipped VRS box must walk the full AABB"
            );
            assert!(span < full, "analytic reference must prune the small box");
        }
    }
}
