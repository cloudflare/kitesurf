// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// One quad's texture sample and RGBA8 pack for the sampled opaque span. The `zless.sink`
/// write makes the call modify the span's early-Z struct, so its per-triangle vectors stay
/// in memory and the pack constants never span the caller's loop.
#[inline(never)]
pub(super) fn sample_2d_packed(
    samplers: &dyn TextureSampler,
    zless: &mut ZlessTri,
    qx: i32,
    sampler_slot: u8,
    u: Lane4,
    v: Lane4,
) -> [[u8; 4]; 4] {
    zless.sink = qx as u32;
    let sampled = samplers.sample_2d(sampler_slot, u, v);
    pack_rgba8_quad(sampled[0], sampled[1], sampled[2], sampled[3])
}

/// Cold sampled-batch fallback for mirrored wraps or UVs past the packed kernel range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_batch_fallback(
    cache: &mut TileCache,
    tile: Rect,
    unit: &Fast2DUnit<'_>,
    u_buf: &Lane16,
    v_buf: &Lane16,
    qx_buf: &[i32; 4],
    qy_buf: &[i32; 4],
    cov_buf: &[u32; 4],
    n: usize,
    alpha_byte: u8,
) -> u32 {
    let active = if n == QUADS_PER_BATCH {
        Lane16([Lane4::all_ones(); 4])
    } else {
        Lane16(core::array::from_fn(|q| {
            if q < n {
                Lane4::all_ones()
            } else {
                Lane4::zero()
            }
        }))
    };
    let mut rgba = [Lane16::zero(); 4];
    unit.sample_into(u_buf, v_buf, &active, &mut rgba);
    let mut rows = 0u32;
    for q in 0..n {
        let [p0, p1, p2, p3] =
            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
        let px = [
            [p0[0], p0[1], p0[2], p0[3] | alpha_byte],
            [p1[0], p1[1], p1[2], p1[3] | alpha_byte],
            [p2[0], p2[1], p2[2], p2[3] | alpha_byte],
            [p3[0], p3[1], p3[2], p3[3] | alpha_byte],
        ];
        let qx = qx_buf[q];
        let qy = qy_buf[q];
        let cov = cov_buf[q];
        if cov == 0xF {
            let lane0 = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
            cache.color[lane0] = px[0];
            cache.color[(lane0 + 1) & TILE_MASK] = px[1];
            cache.color[(lane0 + TILE_STRIDE) & TILE_MASK] = px[2];
            cache.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = px[3];
        } else {
            let mut m = cov;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let p = qx + (i as i32 & 1);
                let y = qy + (i as i32 >> 1);
                let idx = ((y - tile.y) as usize * TILE_STRIDE + (p - tile.x) as usize) & TILE_MASK;
                cache.color[idx] = px[i & 3];
            }
        }
        rows |= quad_row_mask(qy, tile.y, cov);
    }
    rows
}

/// Writes up to four sampled quads from one 16-lane `Fast2DUnit` batch into the tile cache.
/// The packed kernel returns interleaved RGBA8 quads directly, with no f32 pack pass.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_batch_into(
    cache: &mut TileCache,
    tile: Rect,
    unit: &Fast2DUnit<'_>,
    u_buf: &Lane16,
    v_buf: &Lane16,
    qx_buf: &[i32; 4],
    qy_buf: &[i32; 4],
    cov_buf: &[u32; 4],
    px: &mut [[u8; 4]; 16],
    n: usize,
    alpha_byte: u8,
) -> u32 {
    let qm = ((1u16 << n.min(QUADS_PER_BATCH)) - 1) as u8;
    if !unit.sample_u8_packed_4quads(u_buf, v_buf, qm, alpha_byte, px) {
        return write_sampled_quad_batch_fallback(
            cache, tile, unit, u_buf, v_buf, qx_buf, qy_buf, cov_buf, n, alpha_byte,
        );
    }
    let mut rows = 0u32;
    for q in 0..n {
        let ql = q & QUAD_MASK;
        let base = ql * 4;
        let (p0, p1, p2, p3) = (px[base], px[base + 1], px[base + 2], px[base + 3]);
        let qx = qx_buf[ql];
        let qy = qy_buf[ql];
        let cov = cov_buf[ql];
        if cov == 0xF {
            let lane0 = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
            cache.color[lane0] = p0;
            cache.color[(lane0 + 1) & TILE_MASK] = p1;
            cache.color[(lane0 + TILE_STRIDE) & TILE_MASK] = p2;
            cache.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = p3;
        } else {
            let mut m = cov;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let p = qx + (i as i32 & 1);
                let y = qy + (i as i32 >> 1);
                let idx = ((y - tile.y) as usize * TILE_STRIDE + (p - tile.x) as usize) & TILE_MASK;
                cache.color[idx] = px[base + (i & 3)];
            }
        }
        rows |= quad_row_mask(qy, tile.y, cov);
    }
    rows
}

/// Test-only entry preserving the `[Lane4; 4]` buffer signature used by unit tests.
#[cfg(test)]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_sampled_quad_batch(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx_buf: &[i32; 4],
    qy_buf: &[i32; 4],
    cov_buf: &[u32; 4],
    n: usize,
    alpha_byte: u8,
) -> u32 {
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let mut px = [[0u8; 4]; 16];
    write_sampled_quad_batch_into(
        cache, tile, &unit, &u16, &v16, qx_buf, qy_buf, cov_buf, &mut px, n, alpha_byte,
    )
}

/// Cold sampled-strip fallback for mirrored wraps or UVs past the packed kernel range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_strip_fallback(
    cache: &mut TileCache,
    tile: Rect,
    unit: &Fast2DUnit<'_>,
    u_buf: &Lane16,
    v_buf: &Lane16,
    qx: i32,
    qy: i32,
    alpha_byte: u8,
) {
    let active = Lane16([Lane4::all_ones(); 4]);
    let mut rgba = [Lane16::zero(); 4];
    unit.sample_into(u_buf, v_buf, &active, &mut rgba);
    let ly = (qy - tile.y) as usize;
    let lx = (qx - tile.x) as usize;
    let base = ly * TILE_STRIDE + lx;
    let Some((head, tail)) = cache.color.split_at_mut_checked(base + TILE_STRIDE) else {
        return;
    };
    let Some(top) = head.get_mut(base..base + 8) else {
        return;
    };
    let Some(bot) = tail.get_mut(..8) else { return };
    for q in 0..4 {
        let [p0, p1, p2, p3] =
            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
        let at = q * 2;
        top[at] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
        top[at + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
        bot[at] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
        bot[at + 1] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
    }
}

/// Splits the 4 interleaved quad results into the 8-pixel top and bottom rows of the
/// tile cache. On wasm each quad is one 16-byte load and each row two 16-byte stores.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn write_sampled_strip_rows(cache: &mut TileCache, base: usize, px: &[[u8; 4]; 16]) {
    let flat = px.as_flattened();
    let (quads, _) = flat.as_chunks::<16>();
    let load = |q: usize| -> v128 {
        let (words, _) = quads[q].as_chunks::<8>();
        u64x2(u64::from_le_bytes(words[0]), u64::from_le_bytes(words[1]))
    };
    let (q0, q1, q2, q3) = (load(0), load(1), load(2), load(3));
    let top01 = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23>(q0, q1);
    let top23 = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23>(q2, q3);
    let bot01 =
        i8x16_shuffle::<8, 9, 10, 11, 12, 13, 14, 15, 24, 25, 26, 27, 28, 29, 30, 31>(q0, q1);
    let bot23 =
        i8x16_shuffle::<8, 9, 10, 11, 12, 13, 14, 15, 24, 25, 26, 27, 28, 29, 30, 31>(q2, q3);
    let store = |dst: &mut [[u8; 4]], v01: v128, v23: v128| {
        let (chunks, _) = dst.as_flattened_mut().as_chunks_mut::<8>();
        chunks[0] = core::arch::wasm32::u64x2_extract_lane::<0>(v01).to_le_bytes();
        chunks[1] = core::arch::wasm32::u64x2_extract_lane::<1>(v01).to_le_bytes();
        chunks[2] = core::arch::wasm32::u64x2_extract_lane::<0>(v23).to_le_bytes();
        chunks[3] = core::arch::wasm32::u64x2_extract_lane::<1>(v23).to_le_bytes();
    };
    if let Some(top) = cache.color.get_mut(base..base + 8) {
        store(top, top01, top23);
    }
    let bot_base = base + TILE_STRIDE;
    if let Some(bot) = cache.color.get_mut(bot_base..bot_base + 8) {
        store(bot, bot01, bot23);
    }
}

/// Splits the 4 interleaved quad results into the 8-pixel top and bottom rows of the
/// tile cache.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn write_sampled_strip_rows(cache: &mut TileCache, base: usize, px: &[[u8; 4]; 16]) {
    let top_px = [px[0], px[1], px[4], px[5], px[8], px[9], px[12], px[13]];
    let bot_px = [px[2], px[3], px[6], px[7], px[10], px[11], px[14], px[15]];
    if let Some(top) = cache.color.get_mut(base..base + 8) {
        top.copy_from_slice(&top_px);
    }
    let bot_base = base + TILE_STRIDE;
    if let Some(bot) = cache.color.get_mut(bot_base..bot_base + 8) {
        bot.copy_from_slice(&bot_px);
    }
}

/// Writes four horizontally adjacent fully covered sampled quads as one 16-lane sample
/// batch. The caller proved all four quads lie inside the tile, so each pixel row is one
/// contiguous 8-pixel copy and no per-pixel coverage or row mask is needed.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_sampled_quad_strip_into(
    cache: &mut TileCache,
    tile: Rect,
    unit: &Fast2DUnit<'_>,
    u_buf: &Lane16,
    v_buf: &Lane16,
    px: &mut [[u8; 4]; 16],
    qx: i32,
    qy: i32,
    alpha_byte: u8,
) {
    if !unit.sample_u8_packed_4quads(u_buf, v_buf, 0xF, alpha_byte, px) {
        write_sampled_quad_strip_fallback(cache, tile, unit, u_buf, v_buf, qx, qy, alpha_byte);
        return;
    }
    let ly = (qy - tile.y) as usize;
    let lx = (qx - tile.x) as usize;
    let base = ly * TILE_STRIDE + lx;
    write_sampled_strip_rows(cache, base, px);
}

/// Test-only entry preserving the `[Lane4; 4]` buffer signature used by unit tests.
#[cfg(test)]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_sampled_quad_strip(
    cache: &mut TileCache,
    tile: Rect,
    unit: Fast2DUnit<'_>,
    u_buf: &[Lane4; 4],
    v_buf: &[Lane4; 4],
    qx: i32,
    qy: i32,
    alpha_byte: u8,
) {
    let u16 = Lane16(*u_buf);
    let v16 = Lane16(*v_buf);
    let mut px = [[0u8; 4]; 16];
    write_sampled_quad_strip_into(cache, tile, &unit, &u16, &v16, &mut px, qx, qy, alpha_byte);
}

impl<'a> Raster<'a> {
    /// Direct scanline blit for a 2-triangle axis-aligned affine `Sampled2D` opaque rect,
    /// bypassing 32x32 tile load/store and per-quad tap recomputation. Returns `true` when
    /// the draw was handled (including an empty clip rect), `false` to fall back.
    #[inline(never)]
    pub(super) fn try_sampled_opaque_rect_blit(&mut self) -> bool {
        /// Largest coordinate accepted before integer rounding makes the rect check inexact.
        const MAX_RECT_COORD: f32 = 16_777_216.0;
        const ZERO_GRAD_EPS: f32 = 1e-7;
        const SAME_GRAD_EPS: f32 = 1e-6;
        const SAME_CONST_EPS: f32 = 1e-5;

        let Some(TrivialFragment::Sampled2D {
            sampler_slot,
            uv_varying_slot,
        }) = self.ctx.fast_color
        else {
            return false;
        };
        let [t0, t1] = self.tris else {
            return false;
        };
        if t0.inv_inv_w <= 0.0 || t1.inv_inv_w <= 0.0 {
            return false;
        }
        let mut xmin = f32::INFINITY;
        let mut xmax = f32::NEG_INFINITY;
        let mut ymin = f32::INFINITY;
        let mut ymax = f32::NEG_INFINITY;
        for p in t0.pos.iter().chain(t1.pos.iter()) {
            if !p[0].is_finite()
                || !p[1].is_finite()
                || p[0].abs() > MAX_RECT_COORD
                || p[1].abs() > MAX_RECT_COORD
            {
                return false;
            }
            xmin = xmin.min(p[0]);
            xmax = xmax.max(p[0]);
            ymin = ymin.min(p[1]);
            ymax = ymax.max(p[1]);
        }
        if xmin >= xmax
            || ymin >= ymax
            || xmin.fract() != 0.0
            || xmax.fract() != 0.0
            || ymin.fract() != 0.0
            || ymax.fract() != 0.0
        {
            return false;
        }
        let corner_mask = |pts: &[[f32; 2]; 3]| -> Option<u8> {
            let mut m = 0u8;
            for p in pts {
                let cx = if p[0] == xmax {
                    1u8
                } else if p[0] == xmin {
                    0
                } else {
                    return None;
                };
                let cy = if p[1] == ymax {
                    1u8
                } else if p[1] == ymin {
                    0
                } else {
                    return None;
                };
                m |= 1u8 << ((cy << 1) | cx);
            }
            (m.count_ones() == 3).then_some(m)
        };
        let (Some(m0), Some(m1)) = (corner_mask(&t0.pos), corner_mask(&t1.pos)) else {
            return false;
        };
        // Together the two corner triangles must cover all four rect corners over one shared
        // diagonal, so their union is the full axis-aligned rect with no gap or overlap.
        let shared = m0 & m1;
        if (m0 | m1) != 0b1111 || (shared != 0b1001 && shared != 0b0110) {
            return false;
        }
        let clip = self.ctx.clip;
        let x0 = (xmin as i32).max(clip.x).max(0);
        let y0 = (ymin as i32).max(clip.y).max(0);
        let x1 = (xmax as i32)
            .min(clip.x + clip.w)
            .min(self.target.width as i32);
        let y1 = (ymax as i32)
            .min(clip.y + clip.h)
            .min(self.target.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        let width = self.target.width as usize;
        let ok = if self.ctx.samplers.is_missing_2d(sampler_slot) {
            let Some(ColorPlane::Rgba8(plane)) = self.target.colors[0].as_mut() else {
                return false;
            };
            if plane.srgb {
                return false;
            }
            let row_bytes = width * 4;
            let x_byte = (x0 as usize) * 4;
            let span_bytes = (x1 - x0) as usize * 4;
            for y in y0..y1 {
                let off = (y as usize) * row_bytes + x_byte;
                let Some(row) = plane.bytes.get_mut(off..off + span_bytes) else {
                    return false;
                };
                for px in row.as_chunks_mut::<4>().0 {
                    *px = [0, 0, 0, 255];
                }
            }
            true
        } else {
            let s = uv_varying_slot as usize;
            zless_tri(&mut self.zless, t0, x0, y0, x1, y1);
            let u0_tri = vary_triple(self.vary, t0.vary_base, s);
            let v0_tri = vary_triple(self.vary, t0.vary_base, s + 1);
            let (gux0, guy0, guc0, gvx0, gvy0, gvc0) =
                Self::affine_uv_grads(&self.zless, Lane4::splat_f32(t0.inv_inv_w), u0_tri, v0_tri);
            zless_tri(&mut self.zless, t1, x0, y0, x1, y1);
            let u1_tri = vary_triple(self.vary, t1.vary_base, s);
            let v1_tri = vary_triple(self.vary, t1.vary_base, s + 1);
            let (gux1, guy1, guc1, gvx1, gvy1, gvc1) =
                Self::affine_uv_grads(&self.zless, Lane4::splat_f32(t1.inv_inv_w), u1_tri, v1_tri);
            let lane0 = |v: Lane4| v.to_f32s()[0];
            if lane0(guy0).abs() > ZERO_GRAD_EPS
                || lane0(gvx0).abs() > ZERO_GRAD_EPS
                || lane0(guy1).abs() > ZERO_GRAD_EPS
                || lane0(gvx1).abs() > ZERO_GRAD_EPS
                || (lane0(gux0) - lane0(gux1)).abs() > SAME_GRAD_EPS
                || (lane0(gvy0) - lane0(gvy1)).abs() > SAME_GRAD_EPS
                || (lane0(guc0) - lane0(guc1)).abs() > SAME_CONST_EPS
                || (lane0(gvc0) - lane0(gvc1)).abs() > SAME_CONST_EPS
            {
                return false;
            }
            let Some(unit) = self.ctx.samplers.fast_2d_unit(sampler_slot) else {
                return false;
            };
            let alpha_byte = if self.ctx.force_opaque_alpha { 0xFF } else { 0 };
            match self.target.colors[0].as_mut() {
                Some(ColorPlane::Rgba8(plane)) if !plane.srgb => unit.blit_axis_aligned_rgba8_rows(
                    &mut plane.bytes,
                    width,
                    x0,
                    y0,
                    x1,
                    y1,
                    gux0,
                    guc0,
                    gvy0,
                    gvc0,
                    alpha_byte,
                ),
                _ => false,
            }
        };
        if ok {
            self.target.mark_color0_dirty(Rect {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            });
        }
        ok
    }

    /// Specialized opaque `Sampled2D` tile loop: edge coverage, one texture sample per quad,
    /// and a direct packed byte write, with no depth, stencil, blend, or VM work.
    #[inline(never)]
    pub(super) fn tile_tri_sampled_opaque(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        sampler_slot: u8,
        uv_varying_slot: u16,
    ) {
        let ctx = self.ctx;
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ly0 = (y0 - tile.y) as usize;
        let ly1 = (y1 - tile.y) as usize;
        self.ensure_color_rows(row_range_mask(ly0, ly1));
        // `0` or `0xFF`: ORing the alpha byte is branchless and skips no sampler work.
        let alpha_byte = if ctx.force_opaque_alpha { 0xFF } else { 0 };
        let edges = tri.edges();
        let stride = TILE_STRIDE;
        let s = uv_varying_slot as usize;
        let vary = self.vary;
        let base = tri.vary_base;
        let affine = (tri.inv_w[0] - tri.inv_w[1]).abs() <= 1e-6
            && (tri.inv_w[0] - tri.inv_w[2]).abs() <= 1e-6;
        let const_inv_inv_w =
            affine.then(|| Lane4::splat_f32(1.0).div(Lane4::splat_f32(tri.inv_w[0])));
        // Equal `iw` makes `inv_w` constant, so the reciprocal is one per tile, not per quad.
        self.zless.const_inv_inv_w = const_inv_inv_w;
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.iwc = tri_lane(tri.inv_w);
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        let affine_grads = const_inv_inv_w.map(|inv_inv_w| {
            let u_tri = vary_triple(vary, base, s);
            let v_tri = vary_triple(vary, base, s + 1);
            Self::affine_uv_grads(&self.zless, inv_inv_w, u_tri, v_tri)
        });
        let fast_unit = ctx.samplers.fast_2d_unit(sampler_slot);
        if let (Some(unit), Some(inv_inv_w)) = (fast_unit, const_inv_inv_w) {
            if (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1) {
                self.tile_tri_sampled_opaque_interior(
                    tri,
                    tile,
                    x0,
                    y0,
                    x1,
                    y1,
                    uv_varying_slot,
                    &unit,
                    inv_inv_w,
                );
                return;
            }
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut u_buf = Lane16::zero();
        let mut v_buf = Lane16::zero();
        let mut px = [[0u8; 4]; 16];
        let mut qx_buf = [0i32; 4];
        let mut qy_buf = [0i32; 4];
        let mut cov_buf = [0u32; 4];
        let mut pending = 0usize;
        let mut rows_acc = 0u32;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let (u_row, v_row) = match affine_grads {
                Some((_, guy, guc, _, gvy, gvc)) => (guy.mul_add(ys, guc), gvy.mul_add(ys, gvc)),
                None => (Lane4::zero(), Lane4::zero()),
            };
            let mut qx = x_start;
            while qx < x1 {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let c0 = e0.ge(self.zless.eth[0]);
                let c1 = e1.ge(self.zless.eth[1]);
                let c2 = e2.ge(self.zless.eth[2]);
                let cov = c0.and(c1).and(c2);
                if cov.mask_any() {
                    let mut cov_bits = cov.bitmask();
                    if qx < x0 || qx + 1 >= x1 || qy < y0 || qy + 1 >= y1 {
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
                    if cov_bits != 0 {
                        let (u, v) = match affine_grads {
                            Some((gux, _, _, gvx, _, _)) => {
                                (gux.mul_add(xs, u_row), gvx.mul_add(xs, v_row))
                            }
                            None => {
                                let w1 = e2.mul(self.zless.inv_area);
                                let w2 = e0.mul(self.zless.inv_area);
                                let inv_inv_w =
                                    Lane4::splat_f32(1.0).div(inv_w_of(&self.zless.iwc, w1, w2));
                                let pw1 = w1.mul(inv_inv_w);
                                let pw2 = w2.mul(inv_inv_w);
                                (
                                    interp_varying(vary, base, s, pw1, pw2),
                                    interp_varying(vary, base, s + 1, pw1, pw2),
                                )
                            }
                        };
                        if let Some(unit) = fast_unit {
                            u_buf.0[pending] = u;
                            v_buf.0[pending] = v;
                            qx_buf[pending] = qx;
                            qy_buf[pending] = qy;
                            cov_buf[pending] = cov_bits;
                            pending += 1;
                            if pending == QUADS_PER_BATCH {
                                rows_acc |= write_sampled_quad_batch_into(
                                    cache, tile, &unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf,
                                    &mut px, pending, alpha_byte,
                                );
                                pending = 0;
                            }
                        } else {
                            let packed = sample_2d_packed(
                                ctx.samplers,
                                &mut self.zless,
                                qx,
                                sampler_slot,
                                u,
                                v,
                            );
                            // One interleaved pixel per lane, with the forced alpha OR'd in.
                            let lane = |i: usize| {
                                let p = packed[i & 3];
                                [p[0], p[1], p[2], p[3] | alpha_byte]
                            };
                            if cov_bits == 0xF {
                                let lane0 = ((qy - tile.y) as usize * stride
                                    + (qx - tile.x) as usize)
                                    & TILE_MASK;
                                cache.color[lane0] = lane(0);
                                cache.color[(lane0 + 1) & TILE_MASK] = lane(1);
                                cache.color[(lane0 + stride) & TILE_MASK] = lane(2);
                                cache.color[(lane0 + stride + 1) & TILE_MASK] = lane(3);
                                cache.mark_color_quad(lane0);
                            } else {
                                let mut m = cov_bits;
                                while m != 0 {
                                    let i = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let px = qx + (i as i32 & 1);
                                    let py = qy + (i as i32 >> 1);
                                    let idx = ((py - tile.y) as usize * stride
                                        + (px - tile.x) as usize)
                                        & TILE_MASK;
                                    cache.color[idx] = lane(i);
                                    cache.mark_color(idx);
                                }
                            }
                        }
                    }
                }
                qx += 2;
            }
            qy += 2;
        }
        if let Some(unit) = fast_unit {
            if pending != 0 {
                rows_acc |= write_sampled_quad_batch_into(
                    cache, tile, &unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf, &mut px,
                    pending, alpha_byte,
                );
            }
            cache.dirty_color |= rows_acc;
        }
    }

    /// Linear gradients of an affine UV pair over sample `(x, y)`: `(du/dx, du/dy, u0,
    /// dv/dx, dv/dy, v0)`, each lane already a splat.
    #[inline(always)]
    pub(super) fn affine_uv_grads(
        zless: &ZlessTri,
        inv_inv_w: Lane4,
        u_tri: (f32, f32, f32),
        v_tri: (f32, f32, f32),
    ) -> (Lane4, Lane4, Lane4, Lane4, Lane4, Lane4) {
        let scale = zless.inv_area.mul(inv_inv_w);
        let (u0, ud1, ud2) = u_tri;
        let (v0, vd1, vd2) = v_tri;
        let (u0, u1, u2) = (
            Lane4::splat_f32(u0),
            Lane4::splat_f32(ud1),
            Lane4::splat_f32(ud2),
        );
        let (v0, v1, v2) = (
            Lane4::splat_f32(v0),
            Lane4::splat_f32(vd1),
            Lane4::splat_f32(vd2),
        );
        let gux = u2.mul_add(zless.ea[0], u1.mul(zless.ea[2])).mul(scale);
        let guy = u2.mul_add(zless.eb[0], u1.mul(zless.eb[2])).mul(scale);
        let guc = u2
            .mul_add(zless.ec[0], u1.mul(zless.ec[2]))
            .mul_add(scale, u0);
        let gvx = v2.mul_add(zless.ea[0], v1.mul(zless.ea[2])).mul(scale);
        let gvy = v2.mul_add(zless.eb[0], v1.mul(zless.eb[2])).mul(scale);
        let gvc = v2
            .mul_add(zless.ec[0], v1.mul(zless.ec[2]))
            .mul_add(scale, v0);
        (gux, guy, guc, gvx, gvy, gvc)
    }

    /// Interior affine sampled tile: the box is provably covered, so no edge tests run.
    /// Fully covered aligned rows take 8-pixel strips of four quads per sample batch;
    /// clipped edge quads take a batched border pass.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_tri_sampled_opaque_interior(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        uv_varying_slot: u16,
        unit: &Fast2DUnit<'_>,
        inv_inv_w: Lane4,
    ) {
        let ctx = self.ctx;
        let alpha_byte = if ctx.force_opaque_alpha { 0xFF } else { 0 };
        let s = uv_varying_slot as usize;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let x_start = x0 & !1;
        let y_start = y0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let u_tri = vary_triple(vary, base, s);
        let v_tri = vary_triple(vary, base, s + 1);
        let (gux, guy, guc, gvx, gvy, gvc) =
            Self::affine_uv_grads(&self.zless, inv_inv_w, u_tri, v_tri);
        let mut u_buf = Lane16::zero();
        let mut v_buf = Lane16::zero();
        let mut px = [[0u8; 4]; 16];
        let mut strips_end = x_int0;
        let mut qy = y_start;
        while qy < y1 {
            let full_row = qy >= y_int0 && qy < y_int1;
            if full_row {
                let ys = quad_ys(qy, &self.zless);
                let u_row = guy.mul_add(ys, guc);
                let v_row = gvy.mul_add(ys, gvc);
                let mut qx = x_int0;
                while qx + 6 < x_int1 {
                    let mut xs = quad_xs(qx, &self.zless);
                    let two = self.zless.two;
                    for k in 0..QUADS_PER_BATCH {
                        u_buf.0[k] = gux.mul_add(xs, u_row);
                        v_buf.0[k] = gvx.mul_add(xs, v_row);
                        xs = xs.add(two);
                    }
                    write_sampled_quad_strip_into(
                        cache, tile, unit, &u_buf, &v_buf, &mut px, qx, qy, alpha_byte,
                    );
                    qx += 2 * QUADS_PER_BATCH as i32;
                }
                strips_end = qx;
            }
            qy += 2;
        }
        let has_x_border = x_start < x_int0 || strips_end < x1;
        let mut qx_buf = [0i32; 4];
        let mut qy_buf = [0i32; 4];
        let mut cov_buf = [0u32; 4];
        let mut pending = 0usize;
        let mut qy = y_start;
        while qy < y1 {
            let full_row = qy >= y_int0 && qy < y_int1;
            if !has_x_border && full_row {
                qy += 2;
                continue;
            }
            let ys = quad_ys(qy, &self.zless);
            let u_row = guy.mul_add(ys, guc);
            let v_row = gvy.mul_add(ys, gvc);
            let mut starts = [0i32; 2];
            let mut ends = [0i32; 2];
            let ranges = if full_row {
                starts[0] = x_start;
                ends[0] = x_int0;
                starts[1] = strips_end;
                ends[1] = x1;
                2
            } else {
                starts[0] = x_start;
                ends[0] = x1;
                1
            };
            for r in 0..ranges {
                let mut qx = starts[r];
                let end = ends[r];
                while qx < end {
                    let mut cov = 0xFu32;
                    if qx < x0 {
                        cov &= !0b0101;
                    }
                    if qx + 1 >= x1 {
                        cov &= !0b1010;
                    }
                    if qy < y0 {
                        cov &= !0b0011;
                    }
                    if qy + 1 >= y1 {
                        cov &= !0b1100;
                    }
                    if cov != 0 {
                        let xs = quad_xs(qx, &self.zless);
                        u_buf.0[pending] = gux.mul_add(xs, u_row);
                        v_buf.0[pending] = gvx.mul_add(xs, v_row);
                        qx_buf[pending] = qx;
                        qy_buf[pending] = qy;
                        cov_buf[pending] = cov;
                        pending += 1;
                        if pending == QUADS_PER_BATCH {
                            write_sampled_quad_batch_into(
                                cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf,
                                &mut px, pending, alpha_byte,
                            );
                            pending = 0;
                        }
                    }
                    qx += 2;
                }
            }
            qy += 2;
        }
        if pending != 0 {
            write_sampled_quad_batch_into(
                cache, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf, &mut px, pending,
                alpha_byte,
            );
        }
        cache.dirty_color |= row_range_mask((y0 - tile.y) as usize, (y1 - tile.y) as usize);
    }

    /// Loads two horizontally adjacent 2x2 depth quads from the cache: two row loads
    /// replace eight scalar loads, then two shuffles split them back into `[TL, TR, BL, BR]`.
    #[inline(always)]
    pub(super) fn load_depth_pair(&self, qx: i32, qy: i32) -> Option<(Lane4, Lane4)> {
        let Some(cache) = self.cache.as_ref() else {
            let buf = self.target.depth.as_ref()?;
            let width = self.target.width as usize;
            let height = self.target.height as usize;
            if qx < 0 || qy < 0 {
                return None;
            }
            let (qxu, qyu) = (qx as usize, qy as usize);
            if qxu + 3 >= width || qyu + 1 >= height {
                return None;
            }
            let idx = qyu * width + qxu;
            let top = buf.get(idx..idx + 4)?;
            let bot = buf.get(idx + width..idx + width + 4)?;
            return Some((
                Lane4::from_f32s(top[0], top[1], bot[0], bot[1]),
                Lane4::from_f32s(top[2], top[3], bot[2], bot[3]),
            ));
        };
        let tile = *self.tile;
        let idx = (qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize;
        let Some(&[a, b, c, d]) = cache.depth.get(idx..idx + 4) else {
            return None;
        };
        let top = Lane4::from_f32s(a, b, c, d);
        let bot_idx = idx + TILE_STRIDE;
        let Some(&[e, f, g, h]) = cache.depth.get(bot_idx..bot_idx + 4) else {
            return None;
        };
        let bot = Lane4::from_f32s(e, f, g, h);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let a = Lane4(i8x16_shuffle::<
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
            >(top.0, bot.0));
            let b = Lane4(i8x16_shuffle::<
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
            >(top.0, bot.0));
            Some((a, b))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let t = top.to_f32s();
            let d = bot.to_f32s();
            Some((
                Lane4::from_f32s(t[0], t[1], d[0], d[1]),
                Lane4::from_f32s(t[2], t[3], d[2], d[3]),
            ))
        }
    }

    /// Cold fallback for `load_depth_pair` when either quad crosses the tile edge.
    #[cold]
    #[inline(never)]
    pub(super) fn load_depth_pair_fallback(&self, qx: i32, qy: i32) -> (Lane4, Lane4) {
        (
            self.load_depth_quad(qx, qy),
            self.load_depth_quad(qx + 2, qy),
        )
    }

    /// Loads a 2x2 depth quad whose four pixels the caller proved lie inside the tile.
    #[inline(always)]
    pub(super) fn load_depth_quad_interior(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            return self.load_depth_quad(qx, qy);
        };
        let tile = *self.tile;
        let idx = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
        let a = cache.depth[idx];
        let b = cache.depth[(idx + 1) & TILE_MASK];
        let c = cache.depth[(idx + TILE_STRIDE) & TILE_MASK];
        let d = cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK];
        Lane4::from_f32s(a, b, c, d)
    }

    /// Read-only early-Z interior depth load: the cache is always present on that path.
    #[inline(always)]
    pub(super) fn load_depth_quad_cache_interior(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            return self.zless.one;
        };
        let tile = *self.tile;
        let idx = ((qy - tile.y) as usize * TILE_STRIDE + (qx - tile.x) as usize) & TILE_MASK;
        Lane4::from_f32s(
            cache.depth[idx],
            cache.depth[(idx + 1) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK],
        )
    }

    /// Boundary fallback for the read-only early-Z walk, outlined so its checks stay cold.
    #[cold]
    #[inline(never)]
    pub(super) fn load_depth_quad_cache_boundary(&self, qx: i32, qy: i32) -> Lane4 {
        self.load_depth_quad(qx, qy)
    }

    /// Loads the 2x2 depth quad `[TL, TR, BL, BR]` from the tile cache.
    #[inline(always)]
    pub(super) fn load_depth_quad(&self, qx: i32, qy: i32) -> Lane4 {
        let Some(cache) = self.cache.as_ref() else {
            let Some(buf) = self.target.depth.as_ref() else {
                return self.zless.one;
            };
            let width = self.target.width as usize;
            let height = self.target.height as usize;
            let load = |x: i32, y: i32| -> f32 {
                if x < 0 || y < 0 {
                    return 1.0;
                }
                let (xu, yu) = (x as usize, y as usize);
                if xu >= width || yu >= height {
                    return 1.0;
                }
                buf.get(yu * width + xu).copied().unwrap_or(1.0)
            };
            return Lane4::from_f32s(
                load(qx, qy),
                load(qx + 1, qy),
                load(qx, qy + 1),
                load(qx + 1, qy + 1),
            );
        };
        let tile = *self.tile;
        let col = qx - tile.x;
        let row = qy - tile.y;
        let stride = TILE_STRIDE;
        if col >= 0 && row >= 0 && col + 1 < TILE_SIZE && row + 1 < TILE_SIZE {
            let idx = row as usize * stride + col as usize;
            if let (Some(&[a, b]), Some(&[c, d])) = (
                cache.depth.get(idx..idx + 2),
                cache.depth.get(idx + stride..idx + stride + 2),
            ) {
                return Lane4::from_f32s(a, b, c, d);
            }
            let idx = idx & TILE_MASK;
            Lane4::from_f32s(
                cache.depth[idx],
                cache.depth[(idx + 1) & TILE_MASK],
                cache.depth[(idx + stride) & TILE_MASK],
                cache.depth[(idx + stride + 1) & TILE_MASK],
            )
        } else {
            // Out-of-tile lanes are masked by the caller, so fold their coordinates back
            // into the tile with the row/column mask instead of clamp constants.
            let load = |dx: i32, dy: i32| {
                let c = ((col + dx) as usize) & (TILE_SIZE as usize - 1);
                let r = ((row + dy) as usize) & (TILE_SIZE as usize - 1);
                cache.depth[(r * stride + c) & TILE_MASK]
            };
            Lane4::from_f32s(load(0, 0), load(1, 0), load(0, 1), load(1, 1))
        }
    }
}
