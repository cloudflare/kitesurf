// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::tile_walk_zless::{tri_row_ctx, tri_row_span, TriRowCtx, DISABLED_SPAN_CTX};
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

type VrsEvalInteriorFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, usize) -> bool;

fn vrs_eval_interior_less(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_interior::<false>(tri, sx, sy, lane_count)
}

fn vrs_eval_interior_lequal(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_interior::<true>(tri, sx, sy, lane_count)
}

/// `0` = `LESS`, `1` = `LEQUAL` uncovered interior super-quad evaluator.
const VRS_EVAL_INTERIOR: [VrsEvalInteriorFn; 2] =
    [vrs_eval_interior_less, vrs_eval_interior_lequal];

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
    let col = ((qx - tile.x) as usize) & (TILE_SIZE as usize - 1);
    let row = ((qy - tile.y) as usize) & (TILE_SIZE as usize - 1);
    let col1 = (col + 1) & (TILE_SIZE as usize - 1);
    let row1 = (row + 1) & (TILE_SIZE as usize - 1);
    let top = (row * TILE_STRIDE) & TILE_MASK;
    let bot = (row1 * TILE_STRIDE) & TILE_MASK;
    Lane4::from_f32s(
        cache.depth[(top + col) & TILE_MASK],
        cache.depth[(top + col1) & TILE_MASK],
        cache.depth[(bot + col) & TILE_MASK],
        cache.depth[(bot + col1) & TILE_MASK],
    )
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

/// Broadcasts lane `idx` of `v` and returns its value, without a branch table.
#[inline(always)]
fn pick_lane_f32(v: Lane4, idx: u32) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_extract_lane, i32x4, i8x16_add, i8x16_splat, i8x16_swizzle};
        // Bytes 0,1,2,3 repeat so adding `idx * 4` selects lane `idx`'s bytes.
        let base = i32x4(0x0302_0100, 0x0302_0100, 0x0302_0100, 0x0302_0100);
        let sel = i8x16_add(base, i8x16_splat((idx * 4) as i8));
        f32x4_extract_lane::<0>(i8x16_swizzle(v.0, sel))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.to_f32s()[idx as usize & 3]
    }
}

/// Picks the lowest covered pixel's centre barycentrics without a jump table bounds check.
/// Matches `(bits.trailing_zeros() & 3)` for every `u32`, including `bits == 0`.
#[inline(always)]
fn pick_cov_lane(w1: Lane4, w2: Lane4, bits: u32) -> (f32, f32) {
    let idx = bits.trailing_zeros() & 3;
    (pick_lane_f32(w1, idx), pick_lane_f32(w2, idx))
}

/// Lane 0 of a splat lane vector, read without unpacking the other lanes.
#[inline(always)]
fn lane0(v: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        core::arch::wasm32::f32x4_extract_lane::<0>(v.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.to_f32s()[0]
    }
}

/// Tile-local row bit pair for a quad row at `py`, matching `quad_row_mask`.
#[inline(always)]
fn row_pair_bits(py: i32, tile_y: i32) -> (u32, u32) {
    let r0 = (py - tile_y) as u32;
    let r1 = r0.wrapping_add(1);
    (
        u32::from(r0 < TILE_SIZE as u32) << (r0 & 31),
        u32::from(r1 < TILE_SIZE as u32) << (r1 & 31),
    )
}

/// Rows touched by two sub-quads on one quad row, combined into one lane mask.
#[inline(always)]
fn row_pair_mask(bits: (u32, u32), qm: u32) -> u32 {
    let m0 = 0u32.wrapping_sub(u32::from(qm & 0b0011 != 0));
    let m1 = 0u32.wrapping_sub(u32::from(qm & 0b1100 != 0));
    (bits.0 & m0) | (bits.1 & m1)
}

/// Selects one preloaded depth quad by sub-quad lane index.
#[inline(always)]
fn pick_depth_quad(d0: Lane4, d1: Lane4, d2: Lane4, d3: Lane4, lane: usize) -> Lane4 {
    match lane & 3 {
        0 => d0,
        1 => d1,
        2 => d2,
        _ => d3,
    }
}

/// Writes one varying UV pair's analytic screen-space gradients for `slot`, merging with the
/// previous lanes through `keep` when the slot is partially staged.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_vrs_uv_grad_slot(
    batch: &mut Batch,
    tri: &PreparedTri,
    src: &[f32],
    u_slot: u16,
    v_slot: u16,
    slot: usize,
    pw1: Lane4,
    pw2: Lane4,
    inv_inv_w: Lane4,
    keep: Option<Lane4>,
) {
    let [p0, p1, p2] = tri.pos;
    let inv_area = tri.inv_area;
    let dw1_dx = (p2[1] - p0[1]) * inv_area;
    let dw1_dy = (p0[0] - p2[0]) * inv_area;
    let dw2_dx = (p0[1] - p1[1]) * inv_area;
    let dw2_dy = (p1[0] - p0[0]) * inv_area;
    let iw = tri.inv_w;
    let diw_dx = Lane4::splat_f32((iw[1] - iw[0]) * dw1_dx + (iw[2] - iw[0]) * dw2_dx);
    let diw_dy = Lane4::splat_f32((iw[1] - iw[0]) * dw1_dy + (iw[2] - iw[0]) * dw2_dy);
    let grad = |s: u16| -> Option<(Lane4, Lane4)> {
        let base = usize::from(s) * 3;
        let Some(&[_, d1, d2]) = src.get(base..base + 3) else {
            return None;
        };
        let delta = Lane4::splat_f32(d1)
            .mul(pw1)
            .add(Lane4::splat_f32(d2).mul(pw2));
        let dn_dx = Lane4::splat_f32(d1 * dw1_dx + d2 * dw2_dx);
        let dn_dy = Lane4::splat_f32(d1 * dw1_dy + d2 * dw2_dy);
        let dx = inv_inv_w.mul(dn_dx.sub(delta.mul(diw_dx)));
        let dy = inv_inv_w.mul(dn_dy.sub(delta.mul(diw_dy)));
        Some((dx, dy))
    };
    let Some((u_dx, u_dy)) = grad(u_slot) else {
        return;
    };
    let Some((v_dx, v_dy)) = grad(v_slot) else {
        return;
    };
    let (mut u_dx, mut u_dy, mut v_dx, mut v_dy) = (u_dx, u_dy, v_dx, v_dy);
    if let Some(mask) = keep {
        u_dx = Lane4::select(mask, u_dx, batch.vrs_du_dx.0[slot]);
        u_dy = Lane4::select(mask, u_dy, batch.vrs_du_dy.0[slot]);
        v_dx = Lane4::select(mask, v_dx, batch.vrs_dv_dx.0[slot]);
        v_dy = Lane4::select(mask, v_dy, batch.vrs_dv_dy.0[slot]);
    }
    batch.vrs_du_dx.0[slot] = u_dx;
    batch.vrs_du_dy.0[slot] = u_dy;
    batch.vrs_dv_dx.0[slot] = v_dx;
    batch.vrs_dv_dy.0[slot] = v_dy;
}

/// Interpolated varying at one staged VRS sample's weights. `+relaxed-simd` fuses both
/// multiplies (`d2*pw2 + d1*pw1 + a`); other targets keep the scalar mul-then-add order so
/// host parity tests stay bit-exact.
#[inline(always)]
pub(super) fn interp_varying_lane(a: f32, d1: f32, d2: f32, pw1: Lane4, pw2: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "relaxed-simd"))]
    {
        let base = Lane4::splat_f32(d1).mul_add(pw1, Lane4::splat_f32(a));
        Lane4::splat_f32(d2).mul_add(pw2, base)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "relaxed-simd")))]
    {
        Lane4::splat_f32(a)
            .add(Lane4::splat_f32(d1).mul(pw1))
            .add(Lane4::splat_f32(d2).mul(pw2))
    }
}

impl<'a> Raster<'a> {
    /// UV slots whose analytic screen-space gradients the sampler reads. Compiled Gale kernels
    /// sample inline and ignore the gradient slots, so skip writing them there.
    #[inline(always)]
    pub(super) fn vrs_uv_grad_slots(&self) -> Option<(u16, u16)> {
        if self.fast_2d.gale_descs_ptr == 0 {
            self.vrs_uv_slots
        } else {
            None
        }
    }

    /// Covered interior super-quad with depth and SIMD early-Z: every sub-quad is inside the
    /// triangle box, so coverage is fixed and the other three lanes step from lane zero.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vrs_eval_superquad_covered<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        lane_count: usize,
    ) -> bool {
        if lane_count != 4 {
            return self.vrs_eval_superquad::<LEQUAL>(
                tri,
                sx,
                sy,
                sx,
                sy,
                sx,
                sy,
                1 | 2 | 4 | 8 | 64,
                lane_count,
            );
        }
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
        let ea0 = self.consts.ea[0];
        let ea2 = self.consts.ea[2];
        let eb0 = self.consts.eb[0];
        let eb2 = self.consts.eb[2];
        let inv_area = self.consts.inv_area;
        let zc = self.consts.zc;
        let xs_l = quad_xs(sx, &self.zless);
        let ys_t = quad_ys(sy, &self.zless);
        let row0_t = eb0.mul(ys_t).add(self.consts.ec[0]);
        let row2_t = eb2.mul(ys_t).add(self.consts.ec[2]);
        let [d0, d1, d2, d3] = load_depth_superquad_interior(cache, tile, sx, sy);
        let inv_s = tri.inv_area;
        let s_dw1_x = (lane0(ea2) * inv_s) * 2.0;
        let s_dw2_x = (lane0(ea0) * inv_s) * 2.0;
        let s_dw1_y = (lane0(eb2) * inv_s) * 2.0;
        let s_dw2_y = (lane0(eb0) * inv_s) * 2.0;
        let w1_0 = xs_l.mul(ea2).add(row2_t).mul(inv_area);
        let w2_0 = xs_l.mul(ea0).add(row0_t).mul(inv_area);
        let c1_0 = Self::quad_center_lane(w1_0);
        let c2_0 = Self::quad_center_lane(w2_0);
        let c1_1 = c1_0 + s_dw1_x;
        let c2_1 = c2_0 + s_dw2_x;
        let c1_2 = c1_0 + s_dw1_y;
        let c2_2 = c2_0 + s_dw2_y;
        let c1_3 = c1_2 + s_dw1_x;
        let c2_3 = c2_2 + s_dw2_x;
        let z_0 = interp_depth_lane(&zc, w1_0, w2_0, bias);
        let s_z1 = lane0(zc[1]);
        let s_z2 = lane0(zc[2]);
        let dz_x = Lane4::splat_f32(s_dw1_x * s_z1 + s_dw2_x * s_z2);
        let dz_y = Lane4::splat_f32(s_dw1_y * s_z1 + s_dw2_y * s_z2);
        let z_1 = z_0.add(dz_x);
        let z_2 = z_0.add(dz_y);
        let z_3 = z_2.add(dz_x);
        let top_bits = row_pair_bits(sy, tile.y);
        let bot_bits = row_pair_bits(sy + 2, tile.y);
        let at0 = q & (VRS_QUADS - 1);
        let at1 = (q + 1) & (VRS_QUADS - 1);
        let at2 = (q + 2) & (VRS_QUADS - 1);
        let at3 = (q + 3) & (VRS_QUADS - 1);
        let pos0 = pack_vrs_origin(sx, sy);
        let pos1 = pack_vrs_origin(sx + 2, sy);
        let pos2 = pack_vrs_origin(sx, sy + 2);
        let pos3 = pack_vrs_origin(sx + 2, sy + 2);
        macro_rules! covered_lane {
            ($slot:expr, $at:expr, $pos:expr, $cur:expr, $c1:expr, $c2:expr, $z:expr) => {{
                self.batch.vrs_c1[$slot] = $c1;
                self.batch.vrs_c2[$slot] = $c2;
                self.batch.vrs_pos[$at] = $pos;
                self.batch.vrs_depth[$at] = $z;
                let zl = sanitize_depth_lane($z);
                let pass = if LEQUAL { zl.le($cur) } else { zl.lt($cur) };
                let ok_bits = pass.bitmask();
                self.batch.vrs_mask[$at] = 0x0F | ((ok_bits as u16 & 0xFF) << 8);
                ok_bits
            }};
        }
        let ok0 = covered_lane!(0, at0, pos0, d0, c1_0, c2_0, z_0);
        let ok1 = covered_lane!(1, at1, pos1, d1, c1_1, c2_1, z_1);
        let ok2 = covered_lane!(2, at2, pos2, d2, c1_2, c2_2, z_2);
        let ok3 = covered_lane!(3, at3, pos3, d3, c1_3, c2_3, z_3);
        let mut rows = self.batch.vrs_rows;
        rows |= row_pair_mask(top_bits, ok0 | ok1);
        rows |= row_pair_mask(bot_bits, ok2 | ok3);
        self.batch.vrs_rows = rows;
        (ok0 | ok1 | ok2 | ok3) != 0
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
        let inv_area = self.consts.inv_area;
        let Some(cache) = self.cache.as_deref() else {
            return self.vrs_eval_superquad_no_cache(
                tri, sx, sy, x0, y0, x1, y1, flags, lane_count, LEQUAL,
            );
        };
        let tile = *self.tile;
        let use_simd_depth = has_pixel_test && !scalar_test;
        let tile_y = tile.y;
        let mut rows = self.batch.vrs_rows;
        let xs_l = quad_xs(sx, &self.zless);
        let xs_r = quad_xs(sx + 2, &self.zless);
        let ys_t = quad_ys(sy, &self.zless);
        let ys_b = quad_ys(sy + 2, &self.zless);
        let row0_t = self.consts.eb[0].mul(ys_t).add(self.consts.ec[0]);
        let row0_b = self.consts.eb[0].mul(ys_b).add(self.consts.ec[0]);
        let row1_t = self.consts.eb[1].mul(ys_t).add(self.consts.ec[1]);
        let row1_b = self.consts.eb[1].mul(ys_b).add(self.consts.ec[1]);
        let row2_t = self.consts.eb[2].mul(ys_t).add(self.consts.ec[2]);
        let row2_b = self.consts.eb[2].mul(ys_b).add(self.consts.ec[2]);
        let top_bits = row_pair_bits(sy, tile_y);
        let bot_bits = row_pair_bits(sy + 2, tile_y);
        let max_off = TILE_SIZE as u32 - 4;
        let in_tile = use_simd_depth
            && ((sx - tile.x) as u32) <= max_off
            && ((sy - tile_y) as u32) <= max_off;
        let [sd0, sd1, sd2, sd3] = if in_tile {
            load_depth_superquad_interior(cache, tile, sx, sy)
        } else {
            [Lane4::zero(); 4]
        };
        for lane in 0..lane_count {
            let odd_x = lane & 1 != 0;
            let bot_y = lane & 2 != 0;
            let qx = sx + ((lane as i32 & 1) << 1);
            let qy = sy + ((lane as i32 >> 1) << 1);
            #[cfg(test)]
            {
                self.vrs_sub_quads += 1;
            }
            let xs = if odd_x { xs_r } else { xs_l };
            let e0 = xs.mul(ea0).add(if bot_y { row0_b } else { row0_t });
            let e2 = xs.mul(ea2).add(if bot_y { row2_b } else { row2_t });
            let mut cov_bits = if covered {
                0xF
            } else {
                let e1 = xs
                    .mul(self.consts.ea[1])
                    .add(if bot_y { row1_b } else { row1_t });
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
            // Helper lanes (`cov_bits == 0`) keep the quad centre so the coarse derivative stencil
            // stays affine; partially covered quads sample a covered pixel to avoid extrapolating
            // curved normals outside thin triangles.
            let w2 = e0.mul(inv_area);
            let w1 = e2.mul(inv_area);
            // `cov_bits` is a 4-lane mask: zero or four set bits are the centre cases.
            let (c1c, c2c) = if cov_bits.count_ones() & 3 == 0 {
                (Self::quad_center_lane(w1), Self::quad_center_lane(w2))
            } else {
                pick_cov_lane(w1, w2, cov_bits)
            };
            let lane_slot = lane & 3;
            self.batch.vrs_c1[lane_slot] = c1c;
            self.batch.vrs_c2[lane_slot] = c2c;
            let z = if needs_z {
                interp_depth_lane(&self.consts.zc, w1, w2, bias)
            } else {
                Lane4::zero()
            };
            let at = (q + lane) & (VRS_QUADS - 1);
            self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
            self.batch.vrs_depth[at] = z;
            let ok_bits = if use_simd_depth && cov_bits != 0 {
                let zl = sanitize_depth_lane(z);
                let cur = if in_tile {
                    pick_depth_quad(sd0, sd1, sd2, sd3, lane)
                } else {
                    load_depth_quad_masked(cache, tile, qx, qy)
                };
                let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                cov_bits & pass.bitmask()
            } else {
                cov_bits
            };
            self.batch.vrs_mask[at] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
            rows |= row_pair_mask(if bot_y { bot_bits } else { top_bits }, ok_bits);
            any_ok |= !scalar_test && ok_bits != 0;
        }
        self.batch.vrs_rows = rows;
        if scalar_test {
            any_ok |= self.vrs_sub_scalar_tests(q, lane_count, front);
        }
        any_ok
    }

    /// Uncovered interior super-quad with depth and SIMD early-Z: all four sub-quads lie
    /// in the clipped box, so each needs one edge test and no clip mask.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn vrs_eval_superquad_interior<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        sx: i32,
        sy: i32,
        lane_count: usize,
    ) -> bool {
        if lane_count != 4 {
            return self.vrs_eval_superquad::<LEQUAL>(
                tri,
                sx,
                sy,
                sx,
                sy,
                sx,
                sy,
                2 | 4 | 8 | 64,
                lane_count,
            );
        }
        let Some(cache) = self.cache.as_deref() else {
            return self.vrs_eval_superquad_no_cache(
                tri,
                sx,
                sy,
                sx,
                sy,
                sx,
                sy,
                2 | 4 | 8 | 64,
                lane_count,
                LEQUAL,
            );
        };
        let tile = *self.tile;
        let bias = tri.depth_bias;
        let q = self.batch.vrs_quads;
        let inv_area = self.consts.inv_area;
        let xs_l = quad_xs(sx, &self.zless);
        let ys_t = quad_ys(sy, &self.zless);
        let two = Lane4::splat_f32(2.0);
        let e0_0 = xs_l
            .mul(self.consts.ea[0])
            .add(self.consts.eb[0].mul(ys_t).add(self.consts.ec[0]));
        let e1_0 = xs_l
            .mul(self.consts.ea[1])
            .add(self.consts.eb[1].mul(ys_t).add(self.consts.ec[1]));
        let e2_0 = xs_l
            .mul(self.consts.ea[2])
            .add(self.consts.eb[2].mul(ys_t).add(self.consts.ec[2]));
        let step0_x = self.consts.ea[0].mul(two);
        let step1_x = self.consts.ea[1].mul(two);
        let step2_x = self.consts.ea[2].mul(two);
        let step0_y = self.consts.eb[0].mul(two);
        let step1_y = self.consts.eb[1].mul(two);
        let step2_y = self.consts.eb[2].mul(two);
        let inv_s = tri.inv_area;
        let s_dw1_x = (lane0(self.consts.ea[2]) * inv_s) * 2.0;
        let s_dw2_x = (lane0(self.consts.ea[0]) * inv_s) * 2.0;
        let s_dw1_y = (lane0(self.consts.eb[2]) * inv_s) * 2.0;
        let s_dw2_y = (lane0(self.consts.eb[0]) * inv_s) * 2.0;
        let c1_base = Self::quad_center_lane(e2_0.mul(inv_area));
        let c2_base = Self::quad_center_lane(e0_0.mul(inv_area));
        let c1_2 = c1_base + s_dw1_y;
        let c2_2 = c2_base + s_dw2_y;
        let [d0, d1, d2, d3] = load_depth_superquad_interior(cache, tile, sx, sy);
        let tile_y = tile.y;
        let top_bits = row_pair_bits(sy, tile_y);
        let bot_bits = row_pair_bits(sy + 2, tile_y);
        let at0 = q & (VRS_QUADS - 1);
        let at1 = (q + 1) & (VRS_QUADS - 1);
        let at2 = (q + 2) & (VRS_QUADS - 1);
        let at3 = (q + 3) & (VRS_QUADS - 1);
        let pos0 = pack_vrs_origin(sx, sy);
        let pos1 = pack_vrs_origin(sx + 2, sy);
        let pos2 = pack_vrs_origin(sx, sy + 2);
        let pos3 = pack_vrs_origin(sx + 2, sy + 2);
        macro_rules! finish_lane {
            ($slot:expr, $at:expr, $pos:expr, $cur:expr, $e0:expr, $e1:expr, $e2:expr,
             $c1:expr, $c2:expr) => {{
                let e0 = $e0;
                let e1 = $e1;
                let e2 = $e2;
                let cov_bits = e0
                    .ge(self.consts.eth[0])
                    .and(e1.ge(self.consts.eth[1]))
                    .and(e2.ge(self.consts.eth[2]))
                    .bitmask();
                let mut c1c = $c1;
                let mut c2c = $c2;
                let mut ok_bits = 0u32;
                if cov_bits != 0 {
                    let w2 = e0.mul(inv_area);
                    let w1 = e2.mul(inv_area);
                    if cov_bits != 0xF {
                        let picked = pick_cov_lane(w1, w2, cov_bits);
                        c1c = picked.0;
                        c2c = picked.1;
                    }
                    let z = interp_depth_lane(&self.consts.zc, w1, w2, bias);
                    self.batch.vrs_pos[$at] = $pos;
                    self.batch.vrs_depth[$at] = z;
                    let zl = sanitize_depth_lane(z);
                    let pass = if LEQUAL { zl.le($cur) } else { zl.lt($cur) };
                    ok_bits = cov_bits & pass.bitmask();
                }
                self.batch.vrs_c1[$slot] = c1c;
                self.batch.vrs_c2[$slot] = c2c;
                self.batch.vrs_mask[$at] =
                    (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
                ok_bits
            }};
        }
        let ok0 = finish_lane!(0, at0, pos0, d0, e0_0, e1_0, e2_0, c1_base, c2_base);
        let ok1 = finish_lane!(
            1,
            at1,
            pos1,
            d1,
            e0_0.add(step0_x),
            e1_0.add(step1_x),
            e2_0.add(step2_x),
            c1_base + s_dw1_x,
            c2_base + s_dw2_x
        );
        let e0_2 = e0_0.add(step0_y);
        let e1_2 = e1_0.add(step1_y);
        let e2_2 = e2_0.add(step2_y);
        let ok2 = finish_lane!(2, at2, pos2, d2, e0_2, e1_2, e2_2, c1_2, c2_2);
        let ok3 = finish_lane!(
            3,
            at3,
            pos3,
            d3,
            e0_2.add(step0_x),
            e1_2.add(step1_x),
            e2_2.add(step2_x),
            c1_2 + s_dw1_x,
            c2_2 + s_dw2_x
        );
        let mut rows = self.batch.vrs_rows;
        rows |= row_pair_mask(top_bits, ok0 | ok1);
        rows |= row_pair_mask(bot_bits, ok2 | ok3);
        self.batch.vrs_rows = rows;
        #[cfg(test)]
        {
            self.vrs_sub_quads += 4;
        }
        (ok0 | ok1 | ok2 | ok3) != 0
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
            let (c1c, c2c) = if cov_bits == 0xF || cov_bits == 0 {
                (Self::quad_center_lane(w1), Self::quad_center_lane(w2))
            } else {
                pick_cov_lane(w1, w2, cov_bits)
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
        let code = usize::from(lequal);
        let simd_path = needs_z && has_pixel_test && simd_z;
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
        // varying value is a plane in the super-quad centre coordinates. Flat varyings
        // bypass plane evaluation to keep their exact bits.
        let direct_affine = covered
            && !needs_z
            && !has_pixel_test
            && tri.inv_inv_w > 0.0
            && self.ctx.flat_mask == 0;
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
                for (((dx, dy), base), v) in affine_dx
                    .iter_mut()
                    .zip(affine_dy.iter_mut())
                    .zip(affine_base.iter_mut())
                    .zip(src.chunks_exact(3).take(stride))
                {
                    let &[a, d1, d2] = v else { continue };
                    let s1 = d1 * scale;
                    let s2 = d2 * scale;
                    *dx = s1 * edges[2].a + s2 * edges[0].a;
                    *dy = s1 * edges[2].b + s2 * edges[0].b;
                    *base = a + s1 * edges[2].c + s2 * edges[0].c;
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
                for ((row, base), dy) in affine_row
                    .iter_mut()
                    .take(stride)
                    .zip(affine_base.iter())
                    .zip(affine_dy.iter())
                {
                    let top = *base + *dy * y_top;
                    let bot = *base + *dy * y_bot;
                    *row = Lane4::from_f32s(top, top, bot, bot);
                }
            }
            let ly = sy - tile.y;
            let ly_ok = ly >= 0 && (ly & 3) == 0;
            let mut sx = span_x0;
            while sx < span_x1 {
                // An 8x8 block holds four super-quads, and a 4-pixel-aligned super-quad lies
                // inside one block, so a rejected block skips the whole group.
                if skip_blocks != 0 && ly_ok {
                    let lx = sx - tile.x;
                    if lx >= 0 && (lx & 3) == 0 && skip_blocks & (1 << hiz_block_local(lx, ly)) != 0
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
                            for ((&dx, &row_base), out) in affine_dx
                                .iter()
                                .take(stride)
                                .zip(affine_row.iter())
                                .zip(fs_in.iter_mut())
                            {
                                let dx = Lane4::splat_f32(dx);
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
                let covered_sq = flags & 1 != 0;
                let any_ok = if covered_sq && interior && simd_path {
                    VRS_EVAL_COVERED[code](self, tri, sx, sy, lane_count)
                } else if !covered_sq && interior && simd_path {
                    VRS_EVAL_INTERIOR[code](self, tri, sx, sy, lane_count)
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
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w), inv_inv_w))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2, inv_inv_w) = match fast {
            Some(triple) => triple,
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
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w), inv_inv_w)
            }
        };
        let zt = tri.z;
        let depth = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.vrs_stage_len = 0;
        let (triples, _) = src.as_chunks::<3>();
        if lo == 0 && len == 4 {
            if let Some((u_slot, v_slot)) = self.vrs_uv_grad_slots() {
                write_vrs_uv_grad_slot(
                    self.batch, tri, src, u_slot, v_slot, slot, pw1, pw2, inv_inv_w, None,
                );
            }
            for (out, &[a, d1, d2]) in self.batch.fs_in.iter_mut().zip(triples) {
                out.0[slot] = interp_varying_lane(a, d1, d2, pw1, pw2);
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
        if let Some((u_slot, v_slot)) = self.vrs_uv_grad_slots() {
            write_vrs_uv_grad_slot(
                self.batch,
                tri,
                src,
                u_slot,
                v_slot,
                slot,
                pw1,
                pw2,
                inv_inv_w,
                Some(keep),
            );
        }
        for (out, &[a, d1, d2]) in self.batch.fs_in.iter_mut().zip(triples) {
            let val = interp_varying_lane(a, d1, d2, pw1, pw2);
            out.0[slot] = Lane4::select(keep, val, out.0[slot]);
        }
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
                Some((bc1.mul(inv_inv_w), bc2.mul(inv_inv_w), inv_inv_w))
            } else {
                None
            }
        } else {
            None
        };
        let (pw1, pw2, inv_inv_w) = match fast {
            Some(triple) => triple,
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
                (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w), inv_inv_w)
            }
        };
        let zt = tri.z;
        let depth = Lane4::splat_f32(zt[0])
            .add(bc1.mul(Lane4::splat_f32(zt[1] - zt[0])))
            .add(bc2.mul(Lane4::splat_f32(zt[2] - zt[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        self.batch.vrs_stage_len = 0;
        let flat_mask = self.ctx.flat_mask;
        let (triples, _) = src.as_chunks::<3>();
        if lo == 0 && len == 4 {
            if let Some((u_slot, v_slot)) = self.vrs_uv_grad_slots() {
                write_vrs_uv_grad_slot(
                    self.batch, tri, src, u_slot, v_slot, slot, pw1, pw2, inv_inv_w, None,
                );
            }
            for (i, (out, &[a, d1, d2])) in self.batch.fs_in.iter_mut().zip(triples).enumerate() {
                out.0[slot] = if (flat_mask >> i) & 1 != 0 {
                    Lane4::splat_bits(a.to_bits())
                } else {
                    interp_varying_lane(a, d1, d2, pw1, pw2)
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
        if let Some((u_slot, v_slot)) = self.vrs_uv_grad_slots() {
            write_vrs_uv_grad_slot(
                self.batch,
                tri,
                src,
                u_slot,
                v_slot,
                slot,
                pw1,
                pw2,
                inv_inv_w,
                Some(keep),
            );
        }
        for (i, (out, &[a, d1, d2])) in self.batch.fs_in.iter_mut().zip(triples).enumerate() {
            let val = if (flat_mask >> i) & 1 != 0 {
                Lane4::splat_bits(a.to_bits())
            } else {
                interp_varying_lane(a, d1, d2, pw1, pw2)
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
            if self.vrs_uv_grad_slots().is_some() {
                let zero = Lane4::zero();
                self.batch.vrs_du_dx.0[slot] = zero;
                self.batch.vrs_du_dy.0[slot] = zero;
                self.batch.vrs_dv_dx.0[slot] = zero;
                self.batch.vrs_dv_dy.0[slot] = zero;
            }
            for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
                let [a, _, _] = v else { continue };
                out.0[slot] = Lane4::splat_bits(a.to_bits());
            }
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        if self.vrs_uv_grad_slots().is_some() {
            let zero = Lane4::zero();
            let b = &mut *self.batch;
            let du_dx = b.vrs_du_dx.0[slot];
            let du_dy = b.vrs_du_dy.0[slot];
            let dv_dx = b.vrs_dv_dx.0[slot];
            let dv_dy = b.vrs_dv_dy.0[slot];
            b.vrs_du_dx.0[slot] = Lane4::select(keep, zero, du_dx);
            b.vrs_du_dy.0[slot] = Lane4::select(keep, zero, du_dy);
            b.vrs_dv_dx.0[slot] = Lane4::select(keep, zero, dv_dx);
            b.vrs_dv_dy.0[slot] = Lane4::select(keep, zero, dv_dy);
        }
        for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
            let [a, _, _] = v else { continue };
            let val = Lane4::splat_bits(a.to_bits());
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
        let stage_len = self.batch.vrs_stage_len;
        if stage_len == 0 {
            self.batch.vrs_stage_start = q;
        }
        // Full-visibility quads shade at the centre; partial quads pick a visible pixel so thin
        // curved triangles do not extrapolate normals outside the triangle into specular spikes.
        let (c1, c2) = if ok_bits == 0xF {
            (Self::quad_center_lane(w1), Self::quad_center_lane(w2))
        } else {
            pick_cov_lane(w1, w2, ok_bits)
        };
        self.batch.vrs_stage_c1[lane] = c1;
        self.batch.vrs_stage_c2[lane] = c2;
        self.batch.vrs_stage_len = stage_len + 1;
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
        let flat_mask = self.ctx.flat_mask;
        if flat_mask == 0 {
            for (v, out) in src.chunks_exact(3).zip(self.batch.fs_in.iter_mut()) {
                let [a, d1, d2] = v else { continue };
                out.0[slot] = interp_varying_lane(*a, *d1, *d2, pw1, pw2);
            }
        } else {
            for (i, (v, out)) in src
                .chunks_exact(3)
                .zip(self.batch.fs_in.iter_mut())
                .enumerate()
            {
                let [a, d1, d2] = v else { continue };
                out.0[slot] = if (flat_mask >> i) & 1 != 0 {
                    Lane4::splat_bits(a.to_bits())
                } else {
                    interp_varying_lane(*a, *d1, *d2, pw1, pw2)
                };
            }
        }
        let zc = self.consts.zc;
        self.batch.depth[slot] = zc[0]
            .add(bc1.mul(zc[1]))
            .add(bc2.mul(zc[2]))
            .add(Lane4::splat_f32(tri.depth_bias));
        let bits = 0xF << (slot * 4);
        self.batch.cov |= bits;
        self.batch.early_ok |= bits;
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

    fn vrs_test_tri(inv_w: [f32; 3], z: [f32; 3]) -> PreparedTri {
        PreparedTri {
            pos: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            z,
            inv_w,
            inv_area: 1.0,
            depth_bias: 0.0,
            min: [0, 0],
            max: [32, 32],
            front_facing: true,
            inv_inv_w: tri_affine_inv_inv_w(inv_w),
            vary_base: 0,
        }
    }

    fn with_vrs_raster(
        vary: &[f32],
        vary_stride: usize,
        flat_mask: u64,
        f: impl FnOnce(&mut Raster<'_>),
    ) {
        let vs = "precision highp float;\nattribute vec2 a_pos;\n\
            void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
        let fs = "precision highp float;\n\
            void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }";
        let prog = compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links");
        let st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            ..DrawState::default()
        };
        let mut t = RenderTarget::new(32, 32, true, true).expect("render target");
        let mut batch = Box::new(Batch::default());
        batch.reset(vary_stride);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: &prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            height: 32.0,
            vary_stride,
            flat_mask,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: false,
            has_stencil: false,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: false,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        });
        let mut raster = Raster::new(
            &mut ctx,
            &[],
            vary,
            &mut batch,
            &mut t,
            None,
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        raster.vrs = true;
        raster.vrs_coarse = false;
        raster.vrs_uv_slots = None;
        f(&mut raster);
    }

    #[allow(clippy::too_many_arguments)]
    fn expected_stage(
        tri: &PreparedTri,
        src: &[f32],
        stride: usize,
        c1: [f32; 4],
        c2: [f32; 4],
        lo: usize,
        len: usize,
        flat_mask: u64,
    ) -> (Vec<f32>, [f32; 4]) {
        let bc1 = Lane4::from_f32s(c1[0], c1[1], c1[2], c1[3]);
        let bc2 = Lane4::from_f32s(c2[0], c2[1], c2[2], c2[3]);
        let inf = Lane4::splat_f32(f32::INFINITY);
        let (pw1, pw2) = if tri.inv_inv_w > 0.0 && bc1.add(bc2).abs().lt(inf).mask_all() {
            let s = Lane4::splat_f32(tri.inv_inv_w);
            (bc1.mul(s), bc2.mul(s))
        } else {
            let iw = tri.inv_w;
            let raw = Lane4::splat_f32(iw[0])
                .add(bc1.mul(Lane4::splat_f32(iw[1] - iw[0])))
                .add(bc2.mul(Lane4::splat_f32(iw[2] - iw[0])));
            let inv_w = Lane4::select(
                raw.le(Lane4::zero()),
                Lane4::splat_f32(f32::MIN_POSITIVE),
                raw,
            );
            let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
            (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w))
        };
        let pw_finite = pw1.add(pw2).abs().lt(inf).mask_all();
        let pw1s = pw1.to_f32s();
        let pw2s = pw2.to_f32s();
        let z = tri.z;
        let depth_v = Lane4::splat_f32(z[0])
            .add(bc1.mul(Lane4::splat_f32(z[1] - z[0])))
            .add(bc2.mul(Lane4::splat_f32(z[2] - z[0])))
            .add(Lane4::splat_f32(tri.depth_bias));
        let depths = depth_v.to_f32s();
        let mut vals = vec![0.0f32; stride * 4];
        for v in 0..stride {
            let [a, d1, d2] = [src[v * 3], src[v * 3 + 1], src[v * 3 + 2]];
            let flat_ok = pw_finite && (flat_mask >> v) & 1 != 0;
            for lane in lo..lo + len {
                vals[v * 4 + lane] = if flat_ok {
                    a
                } else {
                    (a + d1 * pw1s[lane]) + d2 * pw2s[lane]
                };
            }
        }
        (vals, depths)
    }

    #[test]
    pub(super) fn finish_vrs_stage_matches_scalar_across_varyings_masks_and_slots() {
        let tris = [
            ("affine", vrs_test_tri([2.0, 2.0, 2.0], [-0.5, 0.5, 0.25])),
            (
                "perspective",
                vrs_test_tri([0.5, 1.5, 0.25], [-0.5, 0.5, 0.25]),
            ),
        ];
        let quads = [
            (0, 0, 4),
            (0, 1, 1),
            (0, 1, 3),
            (0, 2, 2),
            (1, 3, 1),
            (3, 0, 1),
        ];
        let c1 = [0.1f32, 0.2, 0.3, 0.4];
        let c2 = [0.6f32, 0.5, 0.4, 0.3];
        for stride in 0..=9usize {
            let mut src = Vec::with_capacity(stride * 3);
            for v in 0..stride {
                let a = 0.25 + v as f32 * 0.125;
                if v % 3 == 0 {
                    src.extend_from_slice(&[a, 0.0, 0.0]);
                } else {
                    src.extend_from_slice(&[a, -0.5 + v as f32 * 0.1, 0.375 - v as f32 * 0.05]);
                }
            }
            let flat_masks = [0u64, (1u64 << stride.min(64)) - 1];
            for (name, tri) in &tris {
                for &flat_mask in &flat_masks {
                    with_vrs_raster(&src, stride, flat_mask, |raster| {
                        for &(slot, lo, len) in &quads {
                            for v in 0..stride {
                                for q in 0..QUADS_PER_BATCH {
                                    raster.batch.fs_in[v].0[q] =
                                        Lane4::from_f32s(100.0, 101.0, 102.0, 103.0);
                                }
                            }
                            for q in 0..QUADS_PER_BATCH {
                                raster.batch.depth[q] = Lane4::from_f32s(-7.0, -8.0, -9.0, -10.0);
                            }
                            raster.batch.vrs_stage_c1 = c1;
                            raster.batch.vrs_stage_c2 = c2;
                            raster.batch.vrs_stage_start = slot * 4 + lo;
                            raster.batch.vrs_stage_len = len;
                            let (exp_v, exp_z) =
                                expected_stage(tri, &src, stride, c1, c2, lo, len, flat_mask);
                            raster.finish_vrs_stage(tri, &src);
                            assert_eq!(
                                raster.batch.vrs_stage_len, 0,
                                "{name} stride={stride} flat={flat_mask} slot={slot}"
                            );
                            let out_slot = slot & QUAD_MASK;
                            for v in 0..stride {
                                let got = raster.batch.fs_in[v].0[out_slot].to_f32s();
                                for lane in 0..4 {
                                    let want = if lane >= lo && lane < lo + len {
                                        exp_v[v * 4 + lane]
                                    } else {
                                        [100.0, 101.0, 102.0, 103.0][lane]
                                    };
                                    assert_eq!(
                                        got[lane].to_bits(),
                                        want.to_bits(),
                                        "{name} stride={stride} v={v} flat={flat_mask} \
                                         slot={slot} lo={lo} len={len} lane={lane}"
                                    );
                                }
                            }
                            let got_z = raster.batch.depth[out_slot].to_f32s();
                            for lane in 0..4 {
                                let want = if lane >= lo && lane < lo + len {
                                    exp_z[lane]
                                } else {
                                    [-7.0, -8.0, -9.0, -10.0][lane]
                                };
                                assert_eq!(
                                    got_z[lane].to_bits(),
                                    want.to_bits(),
                                    "{name} stride={stride} z flat={flat_mask} slot={slot} \
                                     lo={lo} len={len} lane={lane}"
                                );
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    pub(super) fn pick_cov_lane_matches_lowest_bit_lane_for_every_mask() {
        let w1 = Lane4::from_f32s(-0.0, 0.0, 1.25, -3.5);
        let w2 = Lane4::from_f32s(4.5, f32::INFINITY, -2.0, 0.75);
        let w1s = w1.to_f32s();
        let w2s = w2.to_f32s();
        for bits in 0..16u32 {
            let idx = (bits.trailing_zeros() as usize) & 3;
            let (got1, got2) = pick_cov_lane(w1, w2, bits);
            assert_eq!(got1.to_bits(), w1s[idx].to_bits(), "bits={bits} w1");
            assert_eq!(got2.to_bits(), w2s[idx].to_bits(), "bits={bits} w2");
        }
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
