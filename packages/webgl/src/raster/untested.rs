// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::vrs_walk::write_vrs_uv_grad_slot;
use super::*;

/// Fills `base + dx*x + dy*y` for an affine triangle's varyings. Near-zero gradients
/// from f32 cancellation snap to `0.0`, keeping a constant scanline bit-identical across
/// x; returns true when every varying depends on at most one axis, and false for flat
/// draws so exact bit patterns bypass the arithmetic.
#[inline(always)]
fn fill_affine_planes(
    edges: &[Edge; 3],
    scale: f32,
    src: &[f32],
    base: &mut [f32; MAX_VARYING_SLOTS],
    dx: &mut [f32; MAX_VARYING_SLOTS],
    dy: &mut [f32; MAX_VARYING_SLOTS],
    flat_mask: u64,
) -> bool {
    if flat_mask != 0 {
        return false;
    }
    for (v, ((b, x), y)) in src
        .chunks_exact(3)
        .zip(base.iter_mut().zip(dx.iter_mut()).zip(dy.iter_mut()))
    {
        let [a, d1, d2] = v else { continue };
        let s1 = *d1 * scale;
        let s2 = *d2 * scale;
        let tx = s1 * edges[2].a;
        let ty = s2 * edges[0].a;
        let mut ddx = tx + ty;
        if ddx.abs() <= 1e-7 * (tx.abs() + ty.abs()) {
            ddx = 0.0;
        }
        let ux = s1 * edges[2].b;
        let uy = s2 * edges[0].b;
        let mut ddy = ux + uy;
        if ddy.abs() <= 1e-7 * (ux.abs() + uy.abs()) {
            ddy = 0.0;
        }
        if ddx != 0.0 && ddy != 0.0 {
            return false;
        }
        *b = *a + s1 * edges[2].c + s2 * edges[0].c;
        *x = ddx;
        *y = ddy;
    }
    true
}

/// Evaluates one varying plane at the four lane sample points, keeping a zero x-gradient
/// bit-constant across the lane's x coordinates.
#[inline(always)]
fn affine_plane_lane(base: f32, dx: f32, dy: f32, xs: Lane4, ys: Lane4) -> Lane4 {
    let b = Lane4::splat_f32(base);
    let row = if dy == 0.0 {
        b
    } else {
        Lane4::splat_f32(dy).mul_add(ys, b)
    };
    if dx == 0.0 {
        row
    } else {
        Lane4::splat_f32(dx).mul_add(xs, row)
    }
}

type UntestedVrsAffineFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect, i32, i32, i32, i32) -> bool;

#[allow(clippy::too_many_arguments)]
fn untested_vrs_affine_bounds(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> bool {
    r.tile_tri_opaque_untested_vrs_affine(tri, tile, x0, y0, x1, y1)
}

#[allow(clippy::too_many_arguments)]
fn untested_vrs_affine_full(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> bool {
    r.tile_tri_opaque_untested_vrs_covered_affine(tri, tile, x0, y0, x1, y1)
}

/// `0` = boundary/partial affine VRS scan, `1` = covered full-row affine VRS strip.
const UNTESTED_VRS_AFFINE: [UntestedVrsAffineFn; 2] =
    [untested_vrs_affine_bounds, untested_vrs_affine_full];

type UntestedVrsCoveredFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect) -> bool;

#[inline(never)]
fn untested_vrs_covered_barycentric(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) -> bool {
    r.tile_tri_opaque_untested_vrs_covered_barycentric(tri, tile)
}

#[inline(never)]
fn untested_vrs_covered_barycentric_alt(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) -> bool {
    r.tile_tri_opaque_untested_vrs_covered_barycentric(tri, tile)
}

/// Distinct wrappers keep `wasm-opt` from folding the indirect call back into the dispatcher.
const UNTESTED_VRS_COVERED: [UntestedVrsCoveredFn; 2] = [
    untested_vrs_covered_barycentric,
    untested_vrs_covered_barycentric_alt,
];

type UntestedVrsFlatFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32);

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn untested_vrs_flat_a(r: &mut Raster<'_>, tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    r.tile_tri_opaque_untested_vrs_flat_quads(tri, x0, y0, x1, y1);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn untested_vrs_flat_b(r: &mut Raster<'_>, tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) {
    r.tile_tri_opaque_untested_vrs_flat_quads(tri, x0, y0, x1, y1);
}

/// Distinct wrappers keep `wasm-opt` from inlining the flat walk into the generic walk.
const UNTESTED_VRS_FLAT: [UntestedVrsFlatFn; 2] = [untested_vrs_flat_a, untested_vrs_flat_b];

/// True when every used varying slot is a flat value stored as `(a, 0, 0)`, so the
/// VRS walk can write the constant directly without barycentric weights.
#[inline(never)]
fn untested_vrs_flat_only_impl(
    tri: &PreparedTri,
    src: &[f32],
    stride: usize,
    flat_mask: u64,
) -> bool {
    if stride == 0 {
        return false;
    }
    let used_mask = if stride >= 64 {
        u64::MAX
    } else {
        (1u64 << stride) - 1
    };
    if flat_mask & used_mask != used_mask {
        return false;
    }
    if !(tri.inv_area.is_finite() && tri.inv_area > 0.0) {
        return false;
    }
    for v in src.chunks_exact(3).take(stride) {
        let [_, d1, d2] = v else { return false };
        if *d1 != 0.0 || *d2 != 0.0 {
            return false;
        }
    }
    true
}

type UntestedVrsFlatOnlyFn = for<'a, 'b> fn(&'a PreparedTri, &'b [f32], usize, u64) -> bool;

#[inline(never)]
fn untested_vrs_flat_only_a(tri: &PreparedTri, src: &[f32], stride: usize, flat_mask: u64) -> bool {
    untested_vrs_flat_only_impl(tri, src, stride, flat_mask)
}

#[inline(never)]
fn untested_vrs_flat_only_b(tri: &PreparedTri, src: &[f32], stride: usize, flat_mask: u64) -> bool {
    untested_vrs_flat_only_impl(tri, src, stride, flat_mask)
}

/// Distinct wrappers keep `wasm-opt` from inlining the flat-slot test into the walk.
const UNTESTED_VRS_FLAT_ONLY: [UntestedVrsFlatOnlyFn; 2] =
    [untested_vrs_flat_only_a, untested_vrs_flat_only_b];

/// True when a covered tile is quad-aligned and inside the clip, so a full row of 16 VRS
/// quads fills one batch without partial edge quads.
#[inline(always)]
fn untested_vrs_full_row(
    tri: &PreparedTri,
    tile: Rect,
    clip: Rect,
    width: i32,
    height: i32,
) -> bool {
    (tile.x & 1) == 0 && (tile.y & 1) == 0 && tri_covers_tile(tri, tile, clip, width, height)
}

/// Runtime-indexed walk dispatch so `wasm-opt -O3` keeps the plane, barycentric, and
/// VRS fallback loops outlined with their own frames instead of folding them together.
type UntestedWalkFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect, i32, i32, i32, i32);
type UntestedFullFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect);

#[allow(clippy::too_many_arguments)]
fn untested_covered_planes(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.tile_tri_opaque_untested_covered_planes(tri, tile, x0, y0, x1, y1);
}

#[allow(clippy::too_many_arguments)]
fn untested_covered_barycentric(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.tile_tri_opaque_untested_covered_barycentric(tri, tile, x0, y0, x1, y1);
}

/// `0` = affine plane step, `1` = barycentric fallback.
const UNTESTED_COVERED_AFFINE: [UntestedWalkFn; 2] =
    [untested_covered_planes, untested_covered_barycentric];

#[allow(clippy::too_many_arguments)]
fn untested_generic_quads(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.tile_tri_opaque_untested_quads(tri, tile, x0, y0, x1, y1);
}

#[allow(clippy::too_many_arguments)]
fn untested_generic_vrs_quads(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.tile_tri_opaque_untested_vrs_quads(tri, tile, x0, y0, x1, y1);
}

/// `0` = non-VRS fine quad walk, `1` = VRS staged quad walk.
const UNTESTED_GENERIC_QUADS: [UntestedWalkFn; 2] =
    [untested_generic_quads, untested_generic_vrs_quads];

fn untested_full_planes(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_full_planes(tri, tile);
}

fn untested_full_general(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_full_general(tri, tile);
}

/// `0` = full-tile affine plane strips, `1` = barycentric general strips.
const UNTESTED_FULL_STRIP: [UntestedFullFn; 2] = [untested_full_planes, untested_full_general];

fn untested_covered_barycentric_fine_a(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_covered_barycentric_fine(tri, tile);
}

/// `0` = fine covered barycentric strip, `1` = general covered full-tile strips. The table
/// keeps the fine strip out of the dispatcher.
const UNTESTED_COVERED_TILE: [UntestedFullFn; 2] =
    [untested_covered_barycentric_fine_a, untested_covered_full];

impl<'a> Raster<'a> {
    /// Untested sibling of `tile_tri_opaque_zless`: no depth test or stencil, so opaque
    /// draws skip the per-pixel test; fast-blend draws also reach here and still read
    /// the loaded tile. A provably interior tile writes every quad straight-line;
    /// boundary tiles keep the generic per-quad coverage.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested(&mut self, tri: &PreparedTri, tile: Rect) {
        if tri.is_rect() {
            self.tile_tri_opaque_untested_rect(tri, tile);
            return;
        }
        self.begin_tri();
        let ctx = self.ctx;
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let affine = tri.inv_inv_w > 0.0;
        if self.vrs {
            // Affine VRS draws step varyings as a screen-space plane and pack a full
            // tile row of 16 quads; other covered tiles take the barycentric row strip,
            // and non-covered draws keep the per-quad walk below.
            if !self.needs_z {
                let full_row = untested_vrs_full_row(
                    tri,
                    tile,
                    ctx.clip,
                    self.target.width as i32,
                    self.target.height as i32,
                );
                if affine {
                    let code = usize::from(full_row);
                    if UNTESTED_VRS_AFFINE[code](self, tri, tile, x0, y0, x1, y1) {
                        return;
                    }
                }
                #[cfg(test)]
                let allow_covered = !self.force_vrs_generic;
                #[cfg(not(test))]
                let allow_covered = true;
                if full_row && allow_covered {
                    let code = usize::from(self.vrs);
                    if UNTESTED_VRS_COVERED[code](self, tri, tile) {
                        return;
                    }
                }
            }
        } else {
            // The full-tile strip writes batch slots directly, so it cannot carry VRS quads.
            // `tri_covers_tile` needs the triangle box to span the tile; the bounds guard
            // rejects the small triangles most tiles see without a call.
            let covers_tile = tile.w == TILE_SIZE
                && tile.h == TILE_SIZE
                && tri.min[0] <= tile.x
                && tri.min[1] <= tile.y
                && tri.max[0] >= tile.x + TILE_SIZE
                && tri.max[1] >= tile.y + TILE_SIZE
                && tri_covers_tile(
                    tri,
                    tile,
                    ctx.clip,
                    self.target.width as i32,
                    self.target.height as i32,
                );
            let covered = covers_tile || (affine && box_interior(tri, x0, y0, x1, y1));
            // Only an affine strip needs the covered walk; non-affine or depth-reading
            // covered tiles keep the generic quad loop or the full-tile walk.
            let simple = ctx.vary_stride == 0 && !self.needs_z;
            let exact_axis = affine && !simple && {
                let edges = tri.edges();
                edges[0].b == 0.0 && edges[2].a == 0.0
            };
            let affine_strip = exact_axis || (affine && !self.needs_z);
            let call_affine = covered && affine_strip;
            if call_affine {
                UNTESTED_COVERED[0](self, tri, tile);
                return;
            }
            if covers_tile {
                let blocked = u32::from(self.quad_skip_weights)
                    | u32::from(self.quad_path_a)
                    | ((tile.x | tile.y) & 1) as u32;
                UNTESTED_COVERED_TILE[usize::from(blocked != 0)](self, tri, tile);
                return;
            }
        }
        // A queued batch from another triangle with a different facing flushes once here,
        // so the quad loop needs no per-quad facing check.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        UNTESTED_GENERIC_QUADS[usize::from(self.vrs)](self, tri, tile, x0, y0, x1, y1);
    }

    /// Generic non-VRS quad walk for untested draws: small non-affine triangles and affine
    /// draws whose plane path declined. Kept out of the dispatcher so the VRS staging
    /// path's register pressure cannot spill this loop across its batch queue call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_quads(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        if self.batch.quads == 0 {
            self.batch.front = tri.front_facing;
        }
        let edges = tri.edges();
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let inv_area = Lane4::splat_f32(tri.inv_area);
        let needs_z = self.needs_z;
        if needs_z {
            self.zless.zc = tri_lane(tri.z);
            self.zless.bias = tri.depth_bias;
        }
        if self.need_inv_w {
            let const_inv_inv_w = tri_const_inv_inv_w(tri.inv_w);
            self.zless.const_inv_inv_w = const_inv_inv_w;
            if const_inv_inv_w.is_some() {
                self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
            } else {
                self.zless.iwc = tri_lane(tri.inv_w);
            }
        }
        let zero = self.zless.zero;
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                eb[0].mul(ys).add(ec[0]),
                eb[1].mul(ys).add(ec[1]),
                eb[2].mul(ys).add(ec[2]),
            ];
            let mut qx = x_start;
            loop {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let cov = e0.ge(eth[0]).and(e1.ge(eth[1])).and(e2.ge(eth[2]));
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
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
                        // No depth test, so a same-quad flush is unnecessary: the flush
                        // commits queued quads in order, which keeps painter's order.
                        let w1 = e2.mul(inv_area);
                        let w2 = e0.mul(inv_area);
                        let z = if needs_z {
                            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
                        } else {
                            zero
                        };
                        let rows = quad_row_mask(qy, tile.y, cov_bits);
                        self.queue_fine_quad_inline(
                            tri, qx, qy, cov_bits, cov_bits, w1, w2, z, rows, src,
                        );
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
    }

    /// Generic VRS quad walk for untested draws that are not affine-covered: stages each
    /// covered quad's centre and flushes a full 16-quad batch.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_vrs_quads(
        &mut self,
        tri: &PreparedTri,
        _tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let needs_z = self.needs_z;
        #[cfg(test)]
        let allow_flat = !self.force_vrs_generic;
        #[cfg(not(test))]
        let allow_flat = true;
        if allow_flat
            && !needs_z
            && UNTESTED_VRS_FLAT_ONLY[usize::from(tri.front_facing)](
                tri,
                src,
                stride,
                self.ctx.flat_mask,
            )
        {
            UNTESTED_VRS_FLAT[usize::from(tri.front_facing)](self, tri, x0, y0, x1, y1);
            return;
        }
        let edges = tri.edges();
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let inv_area = Lane4::splat_f32(tri.inv_area);
        if needs_z {
            self.zless.zc = tri_lane(tri.z);
            self.zless.bias = tri.depth_bias;
        }
        let zero = self.zless.zero;
        let two = self.zless.two;
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                eb[0].mul(ys).add(ec[0]),
                eb[1].mul(ys).add(ec[1]),
                eb[2].mul(ys).add(ec[2]),
            ];
            let row_interior = qy >= y_int0 && qy < y_int1;
            let mut qx = x_start;
            let mut xs = quad_xs(qx, &self.zless);
            loop {
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let cov = e0.ge(eth[0]).and(e1.ge(eth[1])).and(e2.ge(eth[2]));
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
                    let interior = row_interior && qx >= x_int0 && qx < x_int1;
                    if !interior {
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
                        let w1 = e2.mul(inv_area);
                        let w2 = e0.mul(inv_area);
                        let z = if needs_z {
                            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
                        } else {
                            zero
                        };
                        self.push_vrs_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
                xs = xs.add(two);
            }
            qy += 2;
            rows -= 1;
        }
        self.finish_staged_vrs(tri);
    }

    /// Flat-only VRS quad walk for untested draws: every varying is a constant flat value,
    /// so coverage still uses the three edge functions but no barycentric weights or
    /// per-quad staging are needed. Flat values are written once per four-quad slot.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_vrs_flat_quads(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let edges = tri.edges();
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let tile_y = self.tile.y;
        self.batch.front = tri.front_facing;
        let mut q = self.batch.vrs_quads;
        let mut cov = self.batch.cov;
        let mut rows_mask = self.batch.vrs_rows;
        let mut stage_start = 0usize;
        let mut stage_len = 0usize;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                eb[0].mul(ys).add(ec[0]),
                eb[1].mul(ys).add(ec[1]),
                eb[2].mul(ys).add(ec[2]),
            ];
            let row_interior = qy >= y_int0 && qy < y_int1;
            let mut qx = x_start;
            loop {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let cov_lane = e0.ge(eth[0]).and(e1.ge(eth[1])).and(e2.ge(eth[2]));
                let mut cov_bits = cov_lane.bitmask();
                if cov_bits != 0 {
                    let interior = row_interior && qx >= x_int0 && qx < x_int1;
                    if !interior {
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
                        let lane = q & 3;
                        let at = q & (VRS_QUADS - 1);
                        if stage_len == 0 {
                            stage_start = q;
                        }
                        stage_len += 1;
                        self.batch.vrs_pos[at] = pack_vrs_origin(qx, qy);
                        let mask = (cov_bits as u16 & 0xFF) | ((cov_bits as u16 & 0xFF) << 8);
                        self.batch.vrs_mask[at] = mask;
                        rows_mask |= quad_row_mask(qy, tile_y, cov_bits);
                        cov |= 1 << at;
                        q += 1;
                        #[cfg(test)]
                        {
                            self.vrs_quads_pushed += 1;
                        }
                        if lane == 3 {
                            self.write_vrs_flat_slot(stage_start, stage_len, src);
                            stage_len = 0;
                            if q == VRS_QUADS {
                                self.batch.vrs_quads = q;
                                self.batch.cov = cov;
                                self.batch.vrs_rows = rows_mask;
                                self.flush();
                                q = 0;
                                cov = 0;
                                rows_mask = 0;
                            }
                        }
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
        if stage_len != 0 {
            self.write_vrs_flat_slot(stage_start, stage_len, src);
        }
        self.batch.vrs_quads = q;
        self.batch.cov = cov;
        self.batch.vrs_rows = rows_mask;
    }

    /// Untested walk for a collapsed rect: every pixel inside its integer bounds is
    /// covered, so the covered fast paths need no edge coverage tests.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_rect(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let ctx = self.ctx;
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // `rect_covers_tile` needs the rect box to span the tile; the bounds guard rejects
        // the small sprites most tiles see without a call.
        let covers_tile = tile.w == TILE_SIZE
            && tile.h == TILE_SIZE
            && tri.min[0] <= tile.x
            && tri.min[1] <= tile.y
            && tri.max[0] >= tile.x + TILE_SIZE
            && tri.max[1] >= tile.y + TILE_SIZE
            && rect_covers_tile(
                tri,
                tile,
                ctx.clip,
                self.target.width as i32,
                self.target.height as i32,
            );
        if self.vrs {
            if !self.needs_z {
                if covers_tile && (tile.x & 1) == 0 && (tile.y & 1) == 0 {
                    if self.tile_tri_opaque_untested_vrs_covered_affine(tri, tile, x0, y0, x1, y1) {
                        return;
                    }
                } else if self.tile_tri_opaque_untested_vrs_rect(tri, tile, x0, y0, x1, y1) {
                    return;
                }
            }
        } else {
            if covers_tile {
                self.tile_tri_opaque_untested_full(tri, tile);
            } else {
                self.tile_tri_opaque_untested_covered_affine(tri, tile);
            }
            return;
        }
        self.tile_tri_opaque_untested_rect_quads(tri, x0, y0, x1, y1);
    }

    /// Affine VRS boundary scan for a rect: coverage comes from the rect bounds, while
    /// the varying planes still use the stored triangle's edges.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_tri_opaque_untested_vrs_rect(
        &mut self,
        tri: &PreparedTri,
        _tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) -> bool {
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return true;
        };
        if self.batch.fs_in.len() < stride {
            return false;
        }
        let edges = tri.edges();
        let scale = tri.inv_area * tri.affine_inv_inv_w();
        let plane_safe = {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            fill_affine_planes(
                &edges,
                scale,
                src,
                affine_base,
                affine_dx,
                affine_dy,
                ctx.flat_mask,
            )
        };
        if !plane_safe {
            return false;
        }
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let mut qx = x_start;
            loop {
                let cov_bits = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                if cov_bits != 0 {
                    self.push_vrs_affine_quad(tri, qx, qy, cov_bits);
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
        self.finish_staged_vrs_affine();
        true
    }

    /// Generic rect quad walk with bounds-only coverage, used when the affine plane
    /// fast paths decline or when depth is read.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_rect_quads(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let ctx = self.ctx;
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        let edges = tri.edges();
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.ea = ea;
        self.zless.eb = eb;
        self.zless.ec = ec;
        self.zless.eth = eth;
        self.zless.inv_area = inv_area;
        let needs_z = self.needs_z;
        let zc = tri_lane(tri.z);
        if needs_z {
            self.zless.zc = zc;
        }
        let const_inv_inv_w = tri_const_inv_inv_w(tri.inv_w);
        self.zless.const_inv_inv_w = const_inv_inv_w;
        if const_inv_inv_w.is_some() {
            self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        } else {
            self.zless.iwc = tri_lane(tri.inv_w);
        }
        let bias = tri.depth_bias;
        self.zless.bias = bias;
        let zero = self.zless.zero;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let vrs = self.vrs;
        let center_weights = self.ctx.state.sample_offset != [0.0, 0.0] && !self.quad_skip_weights;
        if self.batch.quads == 0 {
            self.batch.front = tri.front_facing;
        }
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            loop {
                let cov_bits = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                if cov_bits != 0 {
                    let xs = quad_xs(qx, &self.zless);
                    let e0 = xs.mul(ea[0]).add(ey[0]);
                    let e2 = xs.mul(ea[2]).add(ey[2]);
                    let w1 = e2.mul(inv_area);
                    let w2 = e0.mul(inv_area);
                    let z = if needs_z {
                        interp_depth_lane(&zc, w1, w2, bias)
                    } else {
                        zero
                    };
                    if vrs {
                        self.push_vrs_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                    } else if center_weights {
                        self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                    } else {
                        let rows = quad_row_mask(qy, self.tile.y, cov_bits);
                        self.queue_fine_quad_inline(
                            tri, qx, qy, cov_bits, cov_bits, w1, w2, z, rows, src,
                        );
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
        self.finish_staged_vrs(tri);
    }

    /// Affine VRS boundary scan: fills the screen-space varying planes and returns false
    /// when the triangle needs the generic barycentric VRS path for bit-exact parity.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_tri_opaque_untested_vrs_affine(
        &mut self,
        tri: &PreparedTri,
        _tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) -> bool {
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return true;
        };
        if self.batch.fs_in.len() < stride {
            return false;
        }
        let edges = tri.edges();
        let scale = tri.inv_area * tri.inv_inv_w;
        let plane_safe = {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            fill_affine_planes(
                &edges,
                scale,
                src,
                affine_base,
                affine_dx,
                affine_dy,
                ctx.flat_mask,
            )
        };
        if !plane_safe {
            return false;
        }
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        let ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        let eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        let ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        let eth = edge_thresholds(&edges);
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                eb[0].mul(ys).add(ec[0]),
                eb[1].mul(ys).add(ec[1]),
                eb[2].mul(ys).add(ec[2]),
            ];
            let mut qx = x_start;
            loop {
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let cov = e0.ge(eth[0]).and(e1.ge(eth[1])).and(e2.ge(eth[2]));
                let mut cov_bits = cov.bitmask();
                if cov_bits != 0 {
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
                        self.push_vrs_affine_quad(tri, qx, qy, cov_bits);
                    }
                }
                qx += 2;
                if qx >= x1 {
                    break;
                }
            }
            qy += 2;
            rows -= 1;
        }
        self.finish_staged_vrs_affine();
        true
    }

    /// Covered full-row affine VRS strip: a 32-pixel aligned row is exactly `VRS_QUADS`
    /// 2x2 quads, so each row fills one batch with one FMA per varying per 4-quad slot and
    /// flushes once. The caller proved the triangle covers the whole tile.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_tri_opaque_untested_vrs_covered_affine(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) -> bool {
        if x0 >= x1 || y0 >= y1 {
            return true;
        }
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return true;
        };
        if self.batch.fs_in.len() < stride {
            return false;
        }
        let edges = tri.edges();
        let scale = tri.inv_area * tri.affine_inv_inv_w();
        let plane_safe = {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            fill_affine_planes(
                &edges,
                scale,
                src,
                affine_base,
                affine_dx,
                affine_dy,
                ctx.flat_mask,
            )
        };
        if !plane_safe {
            return false;
        }
        // This path fills whole 16-quad rows from slot 0, so any queued batch lands first.
        if self.pending_len() > 0 || self.batch.multi_tri {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        let x_start = x0 & !1;
        let x0f = x_start as f32;
        let xs = [
            Lane4::from_f32s(x0f + 1.0, x0f + 3.0, x0f + 5.0, x0f + 7.0),
            Lane4::from_f32s(x0f + 9.0, x0f + 11.0, x0f + 13.0, x0f + 15.0),
            Lane4::from_f32s(x0f + 17.0, x0f + 19.0, x0f + 21.0, x0f + 23.0),
            Lane4::from_f32s(x0f + 25.0, x0f + 27.0, x0f + 29.0, x0f + 31.0),
        ];
        let x_origin = u64::from(x_start as u32);
        let tile_y = tile.y;
        if let Some((u_slot, v_slot)) = self.vrs_uv_slots {
            let (u, v) = (u_slot as usize, v_slot as usize);
            let (ux, uy, vx, vy) = (
                self.batch.affine_dx[u],
                self.batch.affine_dy[u],
                self.batch.affine_dx[v],
                self.batch.affine_dy[v],
            );
            self.batch.vrs_du_dx = Lane16::splat_f32(ux);
            self.batch.vrs_du_dy = Lane16::splat_f32(uy);
            self.batch.vrs_dv_dx = Lane16::splat_f32(vx);
            self.batch.vrs_dv_dy = Lane16::splat_f32(vy);
        }
        let mut qy = y0 & !1;
        while qy < y1 {
            let y_c = qy as f32 + 1.0;
            {
                let Batch {
                    fs_in,
                    affine_base,
                    affine_dx,
                    affine_dy,
                    vrs_pos,
                    vrs_mask,
                    ..
                } = &mut *self.batch;
                for (((out, &base), &dx), &dy) in fs_in
                    .iter_mut()
                    .zip(affine_base.iter())
                    .zip(affine_dx.iter())
                    .zip(affine_dy.iter())
                {
                    let r = Lane4::splat_f32(base + dy * y_c);
                    out.0 = if dx == 0.0 {
                        [r, r, r, r]
                    } else {
                        let d = Lane4::splat_f32(dx);
                        [
                            d.mul_add(xs[0], r),
                            d.mul_add(xs[1], r),
                            d.mul_add(xs[2], r),
                            d.mul_add(xs[3], r),
                        ]
                    };
                }
                let origin = x_origin | (u64::from(qy as u32) << 32);
                for (q, pos) in vrs_pos.iter_mut().enumerate() {
                    *pos = origin + (2 * q as u64);
                }
                vrs_mask.fill(0x0F0F);
            }
            self.batch.vrs_rows = quad_row_mask(qy, tile_y, 0xF);
            self.batch.vrs_quads = VRS_QUADS;
            self.batch.cov = 0xFFFF;
            self.batch.early_ok = 0xFFFF;
            #[cfg(test)]
            {
                self.vrs_quads_pushed += VRS_QUADS;
            }
            self.flush();
            qy += 2;
        }
        true
    }

    /// Covered full-row perspective VRS strip: every quad in the aligned tile is fully
    /// covered and samples its centre. Four horizontal quads share one `Lane4` group, so
    /// each edge evaluation covers four quads and varyings go straight into the batch.
    /// Centre barycentrics keep the generic path's four-corner average order bit-exact.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_vrs_covered_barycentric(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
    ) -> bool {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return true;
        };
        if self.batch.fs_in.len() < stride {
            return false;
        }
        if self.pending_len() > 0 || self.batch.multi_tri {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        let edge0 = tri.edge(0);
        let edge2 = tri.edge(2);
        let (a0, b0, c0) = (edge0.a, edge0.b, edge0.c);
        let (a2, b2, c2) = (edge2.a, edge2.b, edge2.c);
        let inv_area_s = tri.inv_area;
        let inv_inv_w_const = tri.inv_inv_w;
        let iw = tri.inv_w;
        let iw0 = iw[0];
        let iw1 = iw[1] - iw[0];
        let iw2 = iw[2] - iw[0];
        let flat_mask = ctx.flat_mask
            & if stride == 0 {
                0
            } else if stride >= 64 {
                u64::MAX
            } else {
                (1u64 << stride) - 1
            };
        let x0 = tile.x;
        let tile_y = tile.y;
        let y_end = tile_y + TILE_SIZE;
        let x_origin = u64::from(x0 as u32);
        let groups = 4usize.min(stride.wrapping_add(4));
        let mut qy = tile_y;
        while qy < y_end {
            let yf = qy as f32;
            let yt = yf + 0.5;
            let yb = yf + 1.5;
            let ey0_t = b0 * yt + c0;
            let ey0_b = b0 * yb + c0;
            let ey2_t = b2 * yt + c2;
            let ey2_b = b2 * yb + c2;
            let origin = x_origin | (u64::from(qy as u32) << 32);
            for g in 0..groups {
                let slot = g & QUAD_MASK;
                let qx0 = x0 + (g as i32) * 8;
                let xl = Lane4::from_f32s(
                    qx0 as f32 + 0.5,
                    (qx0 + 2) as f32 + 0.5,
                    (qx0 + 4) as f32 + 0.5,
                    (qx0 + 6) as f32 + 0.5,
                );
                let xr = Lane4::from_f32s(
                    qx0 as f32 + 1.5,
                    (qx0 + 2) as f32 + 1.5,
                    (qx0 + 4) as f32 + 1.5,
                    (qx0 + 6) as f32 + 1.5,
                );
                let inv_area = Lane4::splat_f32(inv_area_s);
                let ea0 = Lane4::splat_f32(a0);
                let xl0 = xl.mul(ea0);
                let xr0 = xr.mul(ea0);
                let ey0_t_l = Lane4::splat_f32(ey0_t);
                let ey0_b_l = Lane4::splat_f32(ey0_b);
                let bc2 = xl0
                    .add(ey0_t_l)
                    .mul(inv_area)
                    .add(xr0.add(ey0_t_l).mul(inv_area))
                    .add(xl0.add(ey0_b_l).mul(inv_area))
                    .add(xr0.add(ey0_b_l).mul(inv_area))
                    .mul(Lane4::splat_f32(0.25));
                let ea2 = Lane4::splat_f32(a2);
                let xl2 = xl.mul(ea2);
                let xr2 = xr.mul(ea2);
                let ey2_t_l = Lane4::splat_f32(ey2_t);
                let ey2_b_l = Lane4::splat_f32(ey2_b);
                let bc1 = xl2
                    .add(ey2_t_l)
                    .mul(inv_area)
                    .add(xr2.add(ey2_t_l).mul(inv_area))
                    .add(xl2.add(ey2_b_l).mul(inv_area))
                    .add(xr2.add(ey2_b_l).mul(inv_area))
                    .mul(Lane4::splat_f32(0.25));
                let fast = if inv_inv_w_const > 0.0 {
                    let inf = Lane4::splat_f32(f32::INFINITY);
                    if bc1.add(bc2).abs().lt(inf).mask_all() {
                        let s = Lane4::splat_f32(inv_inv_w_const);
                        Some((bc1.mul(s), bc2.mul(s), s))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let (pw1, pw2, inv_inv_w) = match fast {
                    Some(triple) => triple,
                    None => {
                        let raw_inv_w = Lane4::splat_f32(iw0)
                            .add(bc1.mul(Lane4::splat_f32(iw1)))
                            .add(bc2.mul(Lane4::splat_f32(iw2)));
                        let inv_w = Lane4::select(
                            raw_inv_w.le(Lane4::zero()),
                            Lane4::splat_f32(f32::MIN_POSITIVE),
                            raw_inv_w,
                        );
                        let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                        (bc1.mul(inv_inv_w), bc2.mul(inv_inv_w), inv_inv_w)
                    }
                };
                {
                    let Batch { fs_in, .. } = &mut *self.batch;
                    if flat_mask == 0 {
                        for (v, out) in src.chunks_exact(3).zip(fs_in.iter_mut()) {
                            let [a, d1, d2] = v else { continue };
                            out.0[slot] = Lane4::splat_f32(*a)
                                .add(Lane4::splat_f32(*d1).mul(pw1))
                                .add(Lane4::splat_f32(*d2).mul(pw2));
                        }
                    } else {
                        for (i, (v, out)) in src.chunks_exact(3).zip(fs_in.iter_mut()).enumerate() {
                            let [a, d1, d2] = v else { continue };
                            out.0[slot] = if (flat_mask >> i) & 1 != 0 {
                                Lane4::splat_bits(a.to_bits())
                            } else {
                                Lane4::splat_f32(*a)
                                    .add(Lane4::splat_f32(*d1).mul(pw1))
                                    .add(Lane4::splat_f32(*d2).mul(pw2))
                            };
                        }
                    }
                }
                if let Some((u_slot, v_slot)) = self.vrs_uv_slots {
                    write_vrs_uv_grad_slot(
                        self.batch, tri, src, u_slot, v_slot, slot, pw1, pw2, inv_inv_w, None,
                    );
                }
            }
            {
                let Batch {
                    vrs_pos, vrs_mask, ..
                } = &mut *self.batch;
                for (q, pos) in vrs_pos.iter_mut().enumerate() {
                    *pos = origin + (2 * q as u64);
                }
                vrs_mask.fill(0x0F0F);
            }
            self.batch.vrs_rows = quad_row_mask(qy, tile_y, 0xF);
            self.batch.vrs_quads = VRS_QUADS;
            self.batch.cov = 0xFFFF;
            self.batch.early_ok = 0xFFFF;
            #[cfg(test)]
            {
                self.vrs_quads_pushed += VRS_QUADS;
            }
            self.flush();
            qy += 2;
        }
        true
    }

    /// Stages one affine VRS quad: the four covered lanes sample the quad centre, while a
    /// partial quad samples its first covered pixel like the generic VRS walk.
    #[inline(always)]
    fn push_vrs_affine_quad(&mut self, tri: &PreparedTri, qx: i32, qy: i32, cov_bits: u32) {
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
        let (sx, sy) = if cov_bits == 0xF {
            (qx as f32 + 1.0, qy as f32 + 1.0)
        } else {
            let l = (cov_bits.trailing_zeros() as usize) & 3;
            (
                qx as f32 + 0.5 + (l & 1) as f32,
                qy as f32 + 0.5 + (l >> 1) as f32,
            )
        };
        self.batch.vrs_stage_c1[lane] = sx;
        self.batch.vrs_stage_c2[lane] = sy;
        self.batch.vrs_stage_len += 1;
        self.batch.vrs_pos[q] = pack_vrs_origin(qx, qy);
        self.batch.vrs_mask[q] = (cov_bits as u16 & 0xFF) | ((cov_bits as u16 & 0xFF) << 8);
        self.batch.vrs_rows |= quad_row_mask(qy, self.tile.y, cov_bits);
        self.batch.cov |= 1 << q;
        let next = q + 1;
        self.batch.vrs_quads = next;
        #[cfg(test)]
        {
            self.vrs_quads_pushed += 1;
        }
        if lane == 3 {
            self.finish_vrs_affine_slot(next == VRS_QUADS);
        }
    }

    /// Completes a staged four-lane affine VRS slot and flushes a full 16-quad batch.
    #[inline(never)]
    fn finish_vrs_affine_slot(&mut self, full: bool) {
        self.finish_vrs_affine_stage();
        if full {
            self.flush();
        }
    }

    /// Flushes staged affine VRS sample coordinates into their shared `Lane4` slot from
    /// the triangle's screen-space varying planes. Partial slots preserve earlier lanes.
    #[inline(never)]
    fn finish_vrs_affine_stage(&mut self) {
        let len = self.batch.vrs_stage_len;
        if len == 0 {
            return;
        }
        let start = self.batch.vrs_stage_start;
        let slot = (start >> 2) & QUAD_MASK;
        let lo = start & 3;
        let hi = lo + len;
        let sx = self.batch.vrs_stage_c1;
        let sy = self.batch.vrs_stage_c2;
        let xs = Lane4::from_f32s(sx[0], sx[1], sx[2], sx[3]);
        let ys = Lane4::from_f32s(sy[0], sy[1], sy[2], sy[3]);
        self.batch.vrs_stage_len = 0;
        let Batch {
            fs_in,
            affine_base,
            affine_dx,
            affine_dy,
            vrs_du_dx,
            vrs_du_dy,
            vrs_dv_dx,
            vrs_dv_dy,
            ..
        } = &mut *self.batch;
        if lo == 0 && len == 4 {
            if let Some((u_slot, v_slot)) = self.vrs_uv_slots {
                let (u, v) = (u_slot as usize, v_slot as usize);
                vrs_du_dx.0[slot] = Lane4::splat_f32(affine_dx[u]);
                vrs_du_dy.0[slot] = Lane4::splat_f32(affine_dy[u]);
                vrs_dv_dx.0[slot] = Lane4::splat_f32(affine_dx[v]);
                vrs_dv_dy.0[slot] = Lane4::splat_f32(affine_dy[v]);
            }
            for (((out, &base), &dx), &dy) in fs_in
                .iter_mut()
                .zip(affine_base.iter())
                .zip(affine_dx.iter())
                .zip(affine_dy.iter())
            {
                out.0[slot] = affine_plane_lane(base, dx, dy, xs, ys);
            }
            return;
        }
        let keep = Lane4::mask_from_bools([
            lo == 0 && hi > 0,
            lo <= 1 && hi > 1,
            lo <= 2 && hi > 2,
            lo <= 3 && hi > 3,
        ]);
        if let Some((u_slot, v_slot)) = self.vrs_uv_slots {
            let (u, v) = (u_slot as usize, v_slot as usize);
            let ux = Lane4::splat_f32(affine_dx[u]);
            let uy = Lane4::splat_f32(affine_dy[u]);
            let vx = Lane4::splat_f32(affine_dx[v]);
            let vy = Lane4::splat_f32(affine_dy[v]);
            vrs_du_dx.0[slot] = Lane4::select(keep, ux, vrs_du_dx.0[slot]);
            vrs_du_dy.0[slot] = Lane4::select(keep, uy, vrs_du_dy.0[slot]);
            vrs_dv_dx.0[slot] = Lane4::select(keep, vx, vrs_dv_dx.0[slot]);
            vrs_dv_dy.0[slot] = Lane4::select(keep, vy, vrs_dv_dy.0[slot]);
        }
        for (((out, &base), &dx), &dy) in fs_in
            .iter_mut()
            .zip(affine_base.iter())
            .zip(affine_dx.iter())
            .zip(affine_dy.iter())
        {
            let val = affine_plane_lane(base, dx, dy, xs, ys);
            out.0[slot] = Lane4::select(keep, val, out.0[slot]);
        }
    }

    /// Flushes any staged affine VRS lanes at the end of a triangle.
    #[inline(always)]
    fn finish_staged_vrs_affine(&mut self) {
        if self.batch.vrs_stage_len != 0 {
            self.finish_vrs_affine_stage();
        }
    }

    /// Covered affine entry for `tile_tri_opaque_untested`: the caller proved every sample
    /// in the clipped box passes every fill rule. A single-axis varying plane with no depth
    /// steps with one FMA per quad; other cases fall back to the barycentric walk.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_covered_affine(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
    ) {
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        // Quads from the previous triangle stay queued while the facing matches, so a
        // tile's overlapping sprites share full 16-lane batches instead of partial flushes.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        if self.batch.quads == 0 {
            self.batch.front = tri.front_facing;
            self.batch.cov = 0;
            self.batch.early_ok = 0;
        }
        let needs_z = self.needs_z;
        // A constant positive `inv_w` with no depth leaves every varying an affine plane in
        // screen space; when every plane depends on one axis, step it per quad with one FMA.
        let mut plane_safe = false;
        if !needs_z {
            let affine = tri.affine_inv_inv_w();
            if affine > 0.0 {
                let edges = tri.edges();
                let scale = tri.inv_area * affine;
                plane_safe = {
                    let Batch {
                        affine_base,
                        affine_dx,
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    fill_affine_planes(
                        &edges,
                        scale,
                        src,
                        affine_base,
                        affine_dx,
                        affine_dy,
                        ctx.flat_mask,
                    )
                };
            }
        }
        UNTESTED_COVERED_AFFINE[usize::from(!plane_safe)](self, tri, tile, x0, y0, x1, y1);
    }

    /// Covered affine barycentric fallback: used when the plane path declines (`needs_z`,
    /// non-constant `inv_w`, or a two-axis varying).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_covered_barycentric(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        let is_rect = tri.is_rect();
        let flat_mask = ctx.flat_mask;
        let need_inv_w = self.need_inv_w;
        let zero = self.zless.zero;
        let edges = tri.edges();
        let needs_z = self.needs_z;
        let skip_w_scale = need_inv_w && tri.inv_w[0] == 1.0;
        // Boundary quads reuse the generic queue, which reads its per-triangle constants
        // from `zless`; keeping the same home avoids spilling them across the strip loops.
        self.zless.ea[0] = Lane4::splat_f32(edges[0].a);
        self.zless.eb[0] = Lane4::splat_f32(edges[0].b);
        self.zless.ec[0] = Lane4::splat_f32(edges[0].c);
        self.zless.ea[2] = Lane4::splat_f32(edges[2].a);
        self.zless.eb[2] = Lane4::splat_f32(edges[2].b);
        self.zless.ec[2] = Lane4::splat_f32(edges[2].c);
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.zc = tri_lane(tri.z);
        self.zless.bias = tri.depth_bias;
        self.zless.inv_w = if need_inv_w {
            Lane4::splat_f32(tri.inv_w[0])
        } else {
            zero
        };
        self.zless.const_inv_inv_w = Some(Lane4::splat_f32(1.0 / tri.inv_w[0]));
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let y_int0 = (y0 + 1) & !1;
        let y_int1 = y1 - 1;
        let builtin_mask = ctx.builtin_mask;
        let need_w_builtin = builtin_mask & FRAG_COORD_W_MASK != 0;
        let need_xy_builtin = builtin_mask & FRAG_COORD_XY_MASK != 0;
        let height = ctx.height;
        let simple = stride == 0 && !needs_z;
        let inv_inv_w_lane = Lane4::splat_f32(1.0 / tri.inv_w[0]);
        #[cfg(test)]
        let exact_axis = !simple && edges[0].b == 0.0 && edges[2].a == 0.0;
        // A horizontal edge 2 leaves `w1` y-only and a horizontal edge 0 leaves `w2`
        // y-only; that term hoists to one row term per varying in the generic order.
        let w1_y_only = !simple && edges[2].a == 0.0;
        let w2_y_only = !simple && !w1_y_only && edges[0].a == 0.0;
        let row_hoist = w1_y_only || w2_y_only;
        if stride != 0 || needs_z {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                let [a, d1, d2] = v else { continue };
                affine_base[i] = *a;
                affine_dx[i] = *d1;
                affine_dy[i] = *d2;
            }
            let n_cols = (((x1 - x_start) + 1) / 2).clamp(0, AFFINE_COLS as i32) as usize;
            let ea0 = self.zless.ea[0];
            let ea2 = self.zless.ea[2];
            for k in 0..n_cols {
                let xs = quad_xs(x_start + 2 * k as i32, &self.zless);
                self.batch.affine_col_w2[k] = xs.mul(ea0);
                self.batch.affine_col_pw2[k] = xs.mul(ea2);
            }
        }
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            let row_interior = qy >= y_int0 && qy < y_int1;
            self.zless.ey[0] = self.zless.eb[0].mul(ys).add(self.zless.ec[0]);
            self.zless.ey[2] = self.zless.eb[2].mul(ys).add(self.zless.ec[2]);
            let frag_y = if need_xy_builtin {
                Lane4::splat_f32(height).sub(ys)
            } else {
                zero
            };
            if row_interior && stride != 0 && row_hoist {
                let inv_area = self.zless.inv_area;
                if w1_y_only {
                    let e2 = self.zless.ey[2].add(zero);
                    let w1 = e2.mul(inv_area);
                    let pw1 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w1
                    } else {
                        w1.mul(inv_inv_w_lane)
                    };
                    let Batch {
                        affine_row,
                        affine_base,
                        affine_dx,
                        ..
                    } = &mut *self.batch;
                    for i in 0..stride {
                        affine_row[i] = if flat_mask != 0 && (flat_mask >> i) & 1 != 0 {
                            Lane4::splat_bits(affine_base[i].to_bits())
                        } else {
                            Lane4::splat_f32(affine_base[i])
                                .add(Lane4::splat_f32(affine_dx[i]).mul(pw1))
                        };
                    }
                } else {
                    let e0 = self.zless.ey[0].add(zero);
                    let w2 = e0.mul(inv_area);
                    let pw2 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w2
                    } else {
                        w2.mul(inv_inv_w_lane)
                    };
                    let Batch {
                        affine_row,
                        affine_base,
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    for i in 0..stride {
                        affine_row[i] = if flat_mask != 0 && (flat_mask >> i) & 1 != 0 {
                            Lane4::splat_bits(affine_base[i].to_bits())
                        } else {
                            Lane4::splat_f32(affine_dy[i]).mul(pw2)
                        };
                    }
                }
            }
            let mut qx = x_start;
            if row_interior {
                while qx < x_int0 && qx < x1 {
                    let cov = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
                while qx < x_int1 {
                    let remaining = (((x_int1 - qx) + 1) / 2) as usize;
                    // Non-rect triangles keep whole four-quad strips and leave partial edge
                    // rows to the generic covered walk.
                    if !is_rect && (self.batch.quads > 0 || remaining < QUADS_PER_BATCH) {
                        if remaining < QUADS_PER_BATCH {
                            break;
                        }
                        self.flush();
                    }
                    let slot_base = self.batch.quads;
                    let room = QUADS_PER_BATCH - slot_base;
                    let n = room.min(remaining);
                    {
                        let col0 = ((qx - x_start) >> 1) as usize;
                        let mut xs_arr = [zero; QUADS_PER_BATCH];
                        if need_xy_builtin {
                            for j in 0..n {
                                let slot = (slot_base + j) & QUAD_MASK;
                                xs_arr[slot] = quad_xs(qx + (j as i32) * 2, &self.zless);
                            }
                        }
                        let zless = &self.zless;
                        let Batch {
                            qx: bqx,
                            qy: bqy,
                            depth,
                            inv_w,
                            frag_x,
                            frag_y: bfy,
                            affine_col_w2,
                            affine_col_pw2,
                            affine_base,
                            affine_dx,
                            affine_dy,
                            affine_row,
                            fs_in,
                            ..
                        } = &mut *self.batch;
                        for j in 0..n {
                            let slot = (slot_base + j) & QUAD_MASK;
                            let slot_qx = qx + (j as i32) * 2;
                            bqx[slot] = slot_qx;
                            bqy[slot] = qy;
                            let (pw1, pw2) = if !simple {
                                let col = col0 + j;
                                let e0 = affine_col_w2[col].add(zless.ey[0]);
                                let e2 = affine_col_pw2[col].add(zless.ey[2]);
                                let inv_area = zless.inv_area;
                                let w1 = e2.mul(inv_area);
                                let w2 = e0.mul(inv_area);
                                if needs_z {
                                    let z = zless.zc[0]
                                        .add(w1.mul(zless.zc[1]))
                                        .add(w2.mul(zless.zc[2]));
                                    let bias = zless.bias;
                                    depth[slot] = if bias != 0.0 {
                                        z.add(Lane4::splat_f32(bias))
                                    } else {
                                        z
                                    };
                                } else {
                                    depth[slot] = zero;
                                }
                                let pw1 = if !need_inv_w {
                                    zero
                                } else if skip_w_scale {
                                    w1
                                } else {
                                    w1.mul(inv_inv_w_lane)
                                };
                                let pw2 = if !need_inv_w {
                                    zero
                                } else if skip_w_scale {
                                    w2
                                } else {
                                    w2.mul(inv_inv_w_lane)
                                };
                                (pw1, pw2)
                            } else {
                                depth[slot] = zero;
                                (zero, zero)
                            };
                            if need_w_builtin {
                                inv_w[slot] = zless.inv_w;
                            }
                            if need_xy_builtin {
                                frag_x[slot] = xs_arr[slot];
                                bfy[slot] = frag_y;
                            }
                            if stride != 0 {
                                for i in 0..stride {
                                    let Some(out) = fs_in.get_mut(i) else {
                                        continue;
                                    };
                                    if flat_mask != 0 && (flat_mask >> i) & 1 != 0 {
                                        out.0[slot] = Lane4::splat_bits(affine_base[i].to_bits());
                                        continue;
                                    }
                                    let t1 = if w1_y_only {
                                        affine_row[i]
                                    } else {
                                        Lane4::splat_f32(affine_base[i])
                                            .add(Lane4::splat_f32(affine_dx[i]).mul(pw1))
                                    };
                                    let t2 = if w2_y_only {
                                        affine_row[i]
                                    } else {
                                        Lane4::splat_f32(affine_dy[i]).mul(pw2)
                                    };
                                    out.0[slot] = t1.add(t2);
                                }
                            }
                        }
                        #[cfg(test)]
                        if !exact_axis {
                            self.direct_affine_quads += n;
                        }
                    }
                    let shift = slot_base * 4;
                    let bits = ((1u32 << (n * 4)) - 1) << shift;
                    self.batch.cov |= bits;
                    self.batch.early_ok |= bits;
                    self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                    self.batch.quads = slot_base + n;
                    if self.batch.quads == QUADS_PER_BATCH {
                        self.flush();
                    }
                    qx += 2 * n as i32;
                }
                while qx < x1 {
                    let cov = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
            } else {
                while qx < x1 {
                    let cov = quad_cov_bounds(qx, qy, x0, y0, x1, y1);
                    if cov != 0 {
                        self.covered_exact_quad(tri, qx, qy, cov, src);
                    }
                    qx += 2;
                }
            }
            qy += 2;
        }
    }

    /// Covered aligned full-tile perspective strip for fine (`!vrs`) draws: every quad in
    /// the tile is fully covered, so each batch of four consecutive 2x2 quads writes the
    /// batch slots straight-line with no edge coverage tests or per-quad queueing. The
    /// edge, weight, depth, and varying arithmetic mirrors the generic fine quad walk.
    #[inline(never)]
    fn tile_tri_opaque_untested_covered_barycentric_fine(&mut self, tri: &PreparedTri, tile: Rect) {
        debug_assert_eq!(tile.w, TILE_SIZE);
        debug_assert_eq!(tile.h, TILE_SIZE);
        debug_assert_eq!((tile.x | tile.y) & 1, 0);
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let base = tri.vary_base;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        if self.batch.fs_in.len() < stride {
            return;
        }
        if self.pending_len() > 0 || self.batch.multi_tri {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        self.batch.rows = 0;
        let edges = tri.edges();
        let edge0 = edges[0];
        let edge2 = edges[2];
        let ea0 = Lane4::splat_f32(edge0.a);
        let eb0 = Lane4::splat_f32(edge0.b);
        let ec0 = Lane4::splat_f32(edge0.c);
        let ea2 = Lane4::splat_f32(edge2.a);
        let eb2 = Lane4::splat_f32(edge2.b);
        let ec2 = Lane4::splat_f32(edge2.c);
        let inv_area = Lane4::splat_f32(tri.inv_area);
        let zero = self.zless.zero;
        let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
        let needs_z = self.needs_z;
        let zc = if needs_z { tri_lane(tri.z) } else { [zero; 3] };
        let bias = tri.depth_bias;
        let need_inv_w = self.need_inv_w;
        let const_inv_inv_w = if need_inv_w {
            tri_const_inv_inv_w(tri.inv_w)
        } else {
            None
        };
        let inv_w0 = if need_inv_w {
            Lane4::splat_f32(tri.inv_w[0])
        } else {
            zero
        };
        let iwc = if need_inv_w {
            tri_lane(tri.inv_w)
        } else {
            [zero; 3]
        };
        let skip_w_scale = const_inv_inv_w.is_some() && tri.inv_w[0] == 1.0;
        let flat_mask = ctx.flat_mask
            & if stride == 0 {
                0
            } else if stride >= 64 {
                u64::MAX
            } else {
                (1u64 << stride) - 1
            };
        let builtin_mask = ctx.builtin_mask;
        let need_w_builtin = builtin_mask & FRAG_COORD_W_MASK != 0;
        let need_xy_builtin = builtin_mask & FRAG_COORD_XY_MASK != 0;
        let height = ctx.height;
        let tile_x = tile.x;
        let tile_y = tile.y;
        let x_end = tile_x + TILE_SIZE;
        let y_end = tile_y + TILE_SIZE;
        let mut qy = tile_y;
        while qy < y_end {
            let yf = qy as f32;
            let ys = Lane4::from_f32s(yf + 0.5, yf + 0.5, yf + 1.5, yf + 1.5);
            let ey0 = eb0.mul(ys).add(ec0);
            let ey2 = eb2.mul(ys).add(ec2);
            let frag_y = if need_xy_builtin {
                let top = height - (yf + 0.5);
                let bot = height - ((qy + 1) as f32 + 0.5);
                Lane4::from_f32s(top, top, bot, bot)
            } else {
                zero
            };
            let row_bits = quad_row_mask(qy, tile_y, 0xF);
            let mut qx = tile_x;
            while qx < x_end {
                let mut pw1s = [zero; QUADS_PER_BATCH];
                let mut pw2s = [zero; QUADS_PER_BATCH];
                {
                    let Batch {
                        qx: bqx,
                        qy: bqy,
                        depth: bdepth,
                        inv_w: binv_w,
                        frag_x,
                        frag_y: bfy,
                        fs_in,
                        ..
                    } = &mut *self.batch;
                    macro_rules! fill_quad {
                        ($k:expr, $qxk:expr) => {{
                            let xs = Lane4::from_f32s(
                                $qxk as f32 + 0.5,
                                $qxk as f32 + 1.5,
                                $qxk as f32 + 0.5,
                                $qxk as f32 + 1.5,
                            );
                            let e0 = xs.mul(ea0).add(ey0);
                            let e2 = xs.mul(ea2).add(ey2);
                            let w1 = e2.mul(inv_area);
                            let w2 = e0.mul(inv_area);
                            let (inv_w, pw1, pw2) = if !need_inv_w {
                                (zero, zero, zero)
                            } else if let Some(inv_inv_w) = const_inv_inv_w {
                                if skip_w_scale {
                                    (inv_w0, w1, w2)
                                } else {
                                    (inv_w0, w1.mul(inv_inv_w), w2.mul(inv_inv_w))
                                }
                            } else {
                                let mut inv_w = iwc[0].add(w1.mul(iwc[1])).add(w2.mul(iwc[2]));
                                if inv_w.le(zero).mask_any() {
                                    inv_w = inv_w.max(min_pos);
                                }
                                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                                (inv_w, w1.mul(inv_inv_w), w2.mul(inv_inv_w))
                            };
                            pw1s[$k] = pw1;
                            pw2s[$k] = pw2;
                            bqx[$k] = $qxk;
                            bqy[$k] = qy;
                            bdepth[$k] = if needs_z {
                                interp_depth_lane(&zc, w1, w2, bias)
                            } else {
                                zero
                            };
                            if need_w_builtin {
                                binv_w[$k] = inv_w;
                            }
                            if need_xy_builtin {
                                frag_x[$k] = Lane4::from_f32s(
                                    $qxk as f32 + 0.5,
                                    $qxk as f32 + 1.5,
                                    $qxk as f32 + 0.5,
                                    $qxk as f32 + 1.5,
                                );
                                bfy[$k] = frag_y;
                            }
                        }};
                    }
                    fill_quad!(0, qx);
                    fill_quad!(1, qx + 2);
                    fill_quad!(2, qx + 4);
                    fill_quad!(3, qx + 6);
                    if stride != 0 {
                        if flat_mask == 0 {
                            for (i, v) in src.chunks_exact(3).enumerate().take(stride) {
                                let [a, d1, d2] = v else { continue };
                                let Some(out) = fs_in.get_mut(i) else {
                                    continue;
                                };
                                let s0 = Lane4::splat_f32(*a);
                                let s1 = Lane4::splat_f32(*d1);
                                let s2 = Lane4::splat_f32(*d2);
                                out.0 = [
                                    s0.add(s1.mul(pw1s[0])).add(s2.mul(pw2s[0])),
                                    s0.add(s1.mul(pw1s[1])).add(s2.mul(pw2s[1])),
                                    s0.add(s1.mul(pw1s[2])).add(s2.mul(pw2s[2])),
                                    s0.add(s1.mul(pw1s[3])).add(s2.mul(pw2s[3])),
                                ];
                            }
                        } else {
                            for (i, v) in src.chunks_exact(3).enumerate().take(stride) {
                                let [a, d1, d2] = v else { continue };
                                let Some(out) = fs_in.get_mut(i) else {
                                    continue;
                                };
                                if (flat_mask >> i) & 1 != 0 {
                                    out.0 = [Lane4::splat_bits(a.to_bits()); QUADS_PER_BATCH];
                                    continue;
                                }
                                let s0 = Lane4::splat_f32(*a);
                                let s1 = Lane4::splat_f32(*d1);
                                let s2 = Lane4::splat_f32(*d2);
                                out.0 = [
                                    s0.add(s1.mul(pw1s[0])).add(s2.mul(pw2s[0])),
                                    s0.add(s1.mul(pw1s[1])).add(s2.mul(pw2s[1])),
                                    s0.add(s1.mul(pw1s[2])).add(s2.mul(pw2s[2])),
                                    s0.add(s1.mul(pw1s[3])).add(s2.mul(pw2s[3])),
                                ];
                            }
                        }
                    }
                }
                self.batch.cov |= 0xFFFF;
                self.batch.early_ok |= 0xFFFF;
                self.batch.rows |= row_bits;
                self.batch.quads = QUADS_PER_BATCH;
                self.flush();
                qx += 2 * QUADS_PER_BATCH as i32;
            }
            qy += 2;
        }
    }

    /// Covered affine strip walk driven by the screen-space varying planes in
    /// `batch.affine_*`: rows hoist `base + dy * ys`, and each quad adds one `dx * xs` FMA.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_untested_covered_planes(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let zero = self.zless.zero;
        let builtin_mask = ctx.builtin_mask;
        let need_w_builtin = builtin_mask & FRAG_COORD_W_MASK != 0;
        let need_xy_builtin = builtin_mask & FRAG_COORD_XY_MASK != 0;
        let height = ctx.height;
        let inv_w = if need_w_builtin {
            Lane4::splat_f32(tri.inv_w[0])
        } else {
            zero
        };
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            let frag_y = if need_xy_builtin {
                Lane4::splat_f32(height).sub(ys)
            } else {
                zero
            };
            {
                let Batch {
                    affine_row,
                    affine_base,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for (row, (&base, &dy)) in affine_row
                    .iter_mut()
                    .zip(affine_base.iter().zip(affine_dy.iter()))
                    .take(stride)
                {
                    let b = Lane4::splat_f32(base);
                    *row = if dy == 0.0 {
                        b
                    } else {
                        Lane4::splat_f32(dy).mul_add(ys, b)
                    };
                }
            }
            let mut qx = x_start;
            while qx < x1 {
                let remaining = ((x1 - qx + 1) / 2) as usize;
                let slot_base = self.batch.quads;
                let room = QUADS_PER_BATCH - slot_base;
                let n = room.min(remaining);
                let mut filled = 0usize;
                let mut all_cov = 0u32;
                {
                    let zless = &self.zless;
                    let Batch {
                        qx: bqx,
                        qy: bqy,
                        depth,
                        inv_w: binv_w,
                        frag_x,
                        frag_y: bfy,
                        affine_row,
                        affine_dx,
                        fs_in,
                        cov: bcov,
                        early_ok: bearly,
                        ..
                    } = &mut *self.batch;
                    let need_xs = stride != 0 || need_xy_builtin;
                    let two = zless.two;
                    let mut xs_q = if need_xs { quad_xs(qx, zless) } else { zero };
                    for j in 0..n {
                        let slot_qx = qx + (j as i32) * 2;
                        let cov = quad_cov_bounds(slot_qx, qy, x0, y0, x1, y1);
                        if cov != 0 {
                            let slot = (slot_base + filled) & QUAD_MASK;
                            let lane0 = slot * 4;
                            *bcov |= cov << lane0;
                            *bearly |= cov << lane0;
                            all_cov |= cov;
                            bqx[slot] = slot_qx;
                            bqy[slot] = qy;
                            depth[slot] = zero;
                            if need_w_builtin {
                                binv_w[slot] = inv_w;
                            }
                            if need_xy_builtin {
                                frag_x[slot] = xs_q;
                                bfy[slot] = frag_y;
                            }
                            let n_vary = stride
                                .min(fs_in.len())
                                .min(affine_row.len())
                                .min(affine_dx.len());
                            if n_vary != 0 {
                                for (out, (&row, &dx)) in fs_in[..n_vary]
                                    .iter_mut()
                                    .zip(affine_row[..n_vary].iter().zip(&affine_dx[..n_vary]))
                                {
                                    out.0[slot] = if dx == 0.0 {
                                        row
                                    } else {
                                        Lane4::splat_f32(dx).mul_add(xs_q, row)
                                    };
                                }
                            }
                            filled += 1;
                        }
                        if need_xs {
                            xs_q = xs_q.add(two);
                        }
                    }
                }
                if filled != 0 {
                    self.batch.rows |= quad_row_mask(qy, tile.y, all_cov);
                    self.batch.quads = slot_base + filled;
                    #[cfg(test)]
                    {
                        self.direct_affine_quads += filled;
                    }
                    if self.batch.quads == QUADS_PER_BATCH {
                        self.flush();
                    }
                }
                qx += 2 * n as i32;
            }
            qy += 2;
        }
    }

    /// One covered quad with the generic loop's exact edge, weight, depth, and varying
    /// arithmetic; used for box-edge and leftover quads.
    #[inline(never)]
    pub(super) fn covered_exact_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        src: &[f32],
    ) {
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let inv_area = self.zless.inv_area;
        let w1 = e2.mul(inv_area);
        let w2 = e0.mul(inv_area);
        let z = if self.needs_z {
            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
        } else {
            self.zless.zero
        };
        if self.ctx.state.sample_offset != [0.0, 0.0] && !self.quad_skip_weights {
            self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
            return;
        }
        if self.batch.quads == 0 {
            self.batch.front = tri.front_facing;
        }
        let rows = quad_row_mask(qy, self.tile.y, cov_bits);
        self.queue_fine_quad_inline(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, rows, src);
    }

    /// Full-tile untested: all 1024 pixels are covered, so each quad is 0xF. Opaque
    /// draws overwrite; fast-blend draws still blend over the loaded tile.
    /// The caller proved every tile corner is strictly inside every edge. A full row is
    /// exactly four 4-quad strips, so each strip fills the batch and flushes once.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_full(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        // A flat draw with no depth, varyings, or builtins only fills the batch slots.
        if !ctx.needs_depth && ctx.builtin_mask == 0 && ctx.vary_stride == 0 {
            if self.vary.get(tri.vary_base..tri.vary_base).is_none() {
                return;
            }
            if self.batch.quads > 0 {
                self.flush();
            }
            self.batch.front = tri.front_facing;
            let mut qy = tile.y;
            let mut rows = (TILE_SIZE / 2) as u32;
            while rows != 0 {
                let mut qx = tile.x;
                let mut strips = (TILE_SIZE as usize / (2 * QUADS_PER_BATCH)) as u32;
                while strips != 0 {
                    let zero = self.zless.zero;
                    for ql in 0..QUADS_PER_BATCH {
                        self.batch.qx[ql] = qx;
                        self.batch.qy[ql] = qy;
                        self.batch.depth[ql] = zero;
                        self.batch.quad_keys[ql] = quad_key(qx, qy);
                        qx += 2;
                    }
                    self.batch.cov |= 0xFFFF;
                    self.batch.early_ok |= 0xFFFF;
                    self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                    self.batch.quads = QUADS_PER_BATCH;
                    self.flush();
                    strips -= 1;
                }
                qy += 2;
                rows -= 1;
            }
            return;
        }
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        // The binner always appends `3 * vary_stride` interleaved varying values.
        let vary = self.vary;
        let base = tri.vary_base;
        let stride = ctx.vary_stride;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        // A constant positive `inv_w` with no depth makes every varying an affine screen
        // plane; when each plane depends on one axis, step it with one FMA per quad.
        let mut plane_safe = false;
        if !needs_z {
            let affine = tri.affine_inv_inv_w();
            if affine > 0.0 {
                let edges = tri.edges();
                let scale = tri.inv_area * affine;
                plane_safe = {
                    let Batch {
                        affine_base,
                        affine_dx,
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    fill_affine_planes(
                        &edges,
                        scale,
                        src,
                        affine_base,
                        affine_dx,
                        affine_dy,
                        ctx.flat_mask,
                    )
                };
            }
        }
        UNTESTED_FULL_STRIP[usize::from(!plane_safe)](self, tri, tile);
    }

    /// General full-tile untested strips: depth, varyings, or builtins are present.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_full_general(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        // The binner always appends `3 * vary_stride` interleaved varying values.
        let vary = self.vary;
        let base = tri.vary_base;
        let stride = ctx.vary_stride;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
        // Every strip below fills all four slots, so an earlier partial batch lands first.
        if self.batch.quads > 0 {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.zless.const_inv_inv_w = if tri.inv_w[0] == tri.inv_w[1] && tri.inv_w[1] == tri.inv_w[2]
        {
            Some(Lane4::splat_f32(1.0).div(Lane4::splat_f32(tri.inv_w[0])))
        } else {
            None
        };
        let edges = tri.edges();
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
        self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        self.zless.zc = tri_lane(tri.z);
        self.zless.iwc = tri_lane(tri.inv_w);
        self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        self.zless.bias = tri.depth_bias;
        // A full tile is 32x32 pixels: 16 quad rows of 4 strips of 4 quads. Counted loops
        // avoid the optimizer's overflow-guard split around runtime `tile + TILE_SIZE` bounds.
        let mut qy = tile.y;
        let mut rows = (TILE_SIZE / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = tile.x;
            let mut strips = (TILE_SIZE as usize / (2 * QUADS_PER_BATCH)) as u32;
            while strips != 0 {
                self.untested_full_quad(qx, qy, 0, needs_z, src);
                self.untested_full_quad(qx + 2, qy, 1, needs_z, src);
                self.untested_full_quad(qx + 4, qy, 2, needs_z, src);
                self.untested_full_quad(qx + 6, qy, 3, needs_z, src);
                qx += 2 * QUADS_PER_BATCH as i32;
                // The strip fills all four batch slots, so one flush commits them in order.
                self.batch.quads = QUADS_PER_BATCH;
                self.flush();
                strips -= 1;
            }
            qy += 2;
            rows -= 1;
        }
    }

    /// Full-tile affine plane strips: rows hoist `base + dy * ys` once, and each quad adds
    /// one `dx * xs` FMA per varying, with no edge, weight, or reciprocal math.
    #[inline(never)]
    fn tile_tri_opaque_untested_full_planes(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        if self.batch.quads > 0 {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        let builtin_mask = ctx.builtin_mask;
        let need_w_builtin = builtin_mask & FRAG_COORD_W_MASK != 0;
        let need_xy_builtin = builtin_mask & FRAG_COORD_XY_MASK != 0;
        let zero = self.zless.zero;
        let inv_w = if need_w_builtin {
            Lane4::splat_f32(tri.inv_w[0])
        } else {
            zero
        };
        let height = ctx.height;
        let mut qy = tile.y;
        let mut rows = (TILE_SIZE / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let frag_y = if need_xy_builtin {
                Lane4::splat_f32(height).sub(ys)
            } else {
                zero
            };
            {
                let Batch {
                    affine_row,
                    affine_base,
                    affine_dy,
                    ..
                } = &mut *self.batch;
                for (row, (&base, &dy)) in affine_row
                    .iter_mut()
                    .zip(affine_base.iter().zip(affine_dy.iter()))
                    .take(stride)
                {
                    let b = Lane4::splat_f32(base);
                    *row = if dy == 0.0 {
                        b
                    } else {
                        Lane4::splat_f32(dy).mul_add(ys, b)
                    };
                }
            }
            let mut qx = tile.x;
            let mut strips = (TILE_SIZE as usize / (2 * QUADS_PER_BATCH)) as u32;
            while strips != 0 {
                let xs = if stride != 0 || need_xy_builtin {
                    let zless = &self.zless;
                    let x0s = quad_xs(qx, zless);
                    let two = zless.two;
                    let x1s = x0s.add(two);
                    let x2s = x1s.add(two);
                    let x3s = x2s.add(two);
                    [x0s, x1s, x2s, x3s]
                } else {
                    [zero; QUADS_PER_BATCH]
                };
                {
                    let Batch {
                        qx: bqx,
                        qy: bqy,
                        depth,
                        inv_w: binv_w,
                        frag_x,
                        frag_y: bfy,
                        affine_row,
                        affine_dx,
                        fs_in,
                        ..
                    } = &mut *self.batch;
                    for (ql, &xs_ql) in xs.iter().enumerate() {
                        bqx[ql] = qx + 2 * ql as i32;
                        bqy[ql] = qy;
                        depth[ql] = zero;
                        if need_w_builtin {
                            binv_w[ql] = inv_w;
                        }
                        if need_xy_builtin {
                            frag_x[ql] = xs_ql;
                            bfy[ql] = frag_y;
                        }
                    }
                    let n_vary = stride
                        .min(fs_in.len())
                        .min(affine_row.len())
                        .min(affine_dx.len());
                    if n_vary != 0 {
                        for (out, (&row, &dx)) in fs_in[..n_vary]
                            .iter_mut()
                            .zip(affine_row[..n_vary].iter().zip(&affine_dx[..n_vary]))
                        {
                            if dx == 0.0 {
                                out.0 = [row; QUADS_PER_BATCH];
                            } else {
                                let d = Lane4::splat_f32(dx);
                                out.0 = [
                                    d.mul_add(xs[0], row),
                                    d.mul_add(xs[1], row),
                                    d.mul_add(xs[2], row),
                                    d.mul_add(xs[3], row),
                                ];
                            }
                        }
                    }
                }
                self.batch.cov |= 0xFFFF;
                self.batch.early_ok |= 0xFFFF;
                self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                self.batch.quads = QUADS_PER_BATCH;
                #[cfg(test)]
                {
                    self.direct_affine_quads += QUADS_PER_BATCH;
                }
                self.flush();
                qx += 2 * QUADS_PER_BATCH as i32;
                strips -= 1;
            }
            qy += 2;
            rows -= 1;
        }
    }

    /// One quad of the full-tile untested strip. Inlined so the strip stays straight-line
    /// with no inner loop stack check; the sample point is rebuilt from `qx` so no vector
    /// stays live across the quad's varying loop.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn untested_full_quad(
        &mut self,
        qx: i32,
        qy: i32,
        ql: usize,
        needs_z: bool,
        src: &[f32],
    ) {
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let w1 = e2.mul(self.zless.inv_area);
        let w2 = e0.mul(self.zless.inv_area);
        let z = if needs_z {
            interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias)
        } else {
            self.zless.zero
        };
        self.queue_quad_slot_pre(qx, qy, 0xF, 0xF, w1, w2, z, ql, src);
    }
}

#[cfg(test)]
mod untested_tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{ColorFormat, ColorPlane, DepthState, StencilState};

    const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_SMOOTH: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb * v_color.rgb, 1.0); }
"#;

    fn vertex(x: f32, y: f32, z: f32, color: [f32; 4]) -> ClipVertex {
        let mut varyings = [0.0; MAX_VARYING_SLOTS];
        varyings[0..4].copy_from_slice(&color);
        ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings,
        }
    }

    fn render_vrs(verts: &[ClipVertex], depth_test: bool) -> (RenderTarget, usize) {
        let prog = compile_and_link(VS_VARY, FS_SMOOTH, GlApi::WebGl1, &[]).expect("link");
        let (w, h) = (64u32, 64u32);
        let mut t = RenderTarget::new(w, h, depth_test, false).expect("target");
        let mut st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        };
        if depth_test {
            st.depth = DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Lequal,
                ..DepthState::default()
            };
            t.clear_depth(1.0, true, None);
        }
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(true);
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        (t, r.vrs_quads_pushed)
    }

    /// The untested VRS staging and deferred finish must match the early-Z `push_vrs_quad`
    /// path bit for bit across tiles, partial groups, and multiple triangles in one batch.
    #[test]
    pub(super) fn vrs_untested_opaque_matches_depth_tested_vrs_across_tiles() {
        let verts = [
            vertex(-0.9, -0.85, -0.5, [0.9, 0.2, 0.1, 1.0]),
            vertex(0.95, -0.6, -0.5, [0.1, 0.8, 0.2, 1.0]),
            vertex(-0.35, 0.9, -0.5, [0.2, 0.3, 0.9, 1.0]),
            vertex(0.6, 0.85, -0.5, [0.7, 0.4, 0.1, 1.0]),
            vertex(-0.75, 0.35, -0.5, [0.3, 0.6, 0.5, 1.0]),
            vertex(0.4, -0.9, -0.5, [0.8, 0.1, 0.7, 1.0]),
        ];
        let (untested, untested_pushed) = render_vrs(&verts, false);
        let (tested, tested_pushed) = render_vrs(&verts, true);
        assert!(untested_pushed > 0, "untested draw must queue VRS quads");
        assert_eq!(
            untested_pushed, tested_pushed,
            "both VRS paths must queue the same quad centres"
        );
        assert_eq!(
            untested.primary_rgba8().unwrap(),
            tested.primary_rgba8().unwrap(),
            "untested VRS must match depth-tested VRS bit for bit"
        );
    }

    const VS_AFFINE_V: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in float a_v;
out float v;
void main() { v = a_v; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_AFFINE_V: &str = r#"#version 300 es
precision highp float;
in float v;
out vec4 fragColor;
void main() { fragColor = vec4(v, 0.0, 0.0, 1.0); }
"#;

    fn varying_v(x: f32, y: f32, v: f32) -> ClipVertex {
        let mut varyings = [0.0; MAX_VARYING_SLOTS];
        varyings[0] = v;
        ClipVertex {
            clip: [x, y, 0.0, 1.0],
            point_size: 1.0,
            varyings,
        }
    }

    /// Fullscreen quad with `v` constant across every scanline on both triangles:
    /// triangle 1 has `v = [0, 0, 1]` and triangle 2 has `v = [0, 1, 1]`.
    fn fullscreen_quad_v() -> [ClipVertex; 6] {
        [
            varying_v(-1.0, -1.0, 0.0),
            varying_v(1.0, -1.0, 0.0),
            varying_v(-1.0, 1.0, 1.0),
            varying_v(1.0, -1.0, 0.0),
            varying_v(1.0, 1.0, 1.0),
            varying_v(-1.0, 1.0, 1.0),
        ]
    }

    fn render_affine_v(w: u32, h: u32, vrs: bool, force_generic: bool) -> (RenderTarget, usize) {
        let prog =
            compile_and_link(VS_AFFINE_V, FS_AFFINE_V, GlApi::WebGl2, &[]).expect("program links");
        let mut t =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).expect("target");
        let st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        };
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(vrs);
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        r.force_vrs_generic = force_generic;
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            &fullscreen_quad_v(),
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        (t, r.vrs_quads_pushed)
    }

    /// Both fullscreen-quad triangles step `v` as a horizontal plane: every covered
    /// 32x32 tile row holds all 16 VRS quads at one bit-identical `v`, and every 2x2
    /// quad broadcasts one centre sample to all four pixels.
    #[test]
    pub(super) fn affine_fullscreen_quad_vrs_v_constant_across_scanlines() {
        let (w, h) = (64u32, 64u32);
        let (t, pushed) = render_affine_v(w, h, true, false);
        assert!(
            pushed >= (w * h / 4) as usize,
            "VRS must queue quad centres"
        );
        let ColorPlane::Rgba32F(plane) = t.colors[0].as_ref().expect("plane") else {
            panic!("expected Rgba32F target");
        };
        // Tile (0,32) is covered by triangle 1 and tile (32,0) by triangle 2; each has
        // 16 scanlines of 16 VRS quads, all sharing one bit-exact `v` per scanline.
        for &(tx, ty) in &[(0usize, 32usize), (32, 0)] {
            for y in ty..ty + 32 {
                let first = plane[(y * w as usize + tx) * 4].to_bits();
                for x in tx..tx + 32 {
                    let idx = (y * w as usize + x) * 4;
                    assert_eq!(
                        plane[idx].to_bits(),
                        first,
                        "tile ({tx},{ty}) row {y} x {x} v drifted"
                    );
                }
            }
            for qy in (ty..ty + 32).step_by(2) {
                for qx in (tx..tx + 32).step_by(2) {
                    let first = plane[(qy * w as usize + qx) * 4].to_bits();
                    for (dx, dy) in [(1, 0), (0, 1), (1, 1)] {
                        let idx = ((qy + dy) * w as usize + qx + dx) * 4;
                        assert_eq!(
                            plane[idx].to_bits(),
                            first,
                            "quad ({qx},{qy}) pixel ({dx},{dy}) not broadcast"
                        );
                    }
                }
            }
        }
    }

    /// The affine VRS plane path stays within one ULP of the generic barycentric VRS
    /// path on raw f32 varyings and packs the same RGBA8 bytes.
    #[test]
    pub(super) fn affine_fullscreen_quad_vrs_matches_generic_vrs() {
        let (w, h) = (64u32, 64u32);
        let (fast, _) = render_affine_v(w, h, true, false);
        let (generic, _) = render_affine_v(w, h, true, true);
        let ColorPlane::Rgba32F(a) = fast.colors[0].as_ref().expect("plane") else {
            panic!("expected Rgba32F target");
        };
        let ColorPlane::Rgba32F(b) = generic.colors[0].as_ref().expect("plane") else {
            panic!("expected Rgba32F target");
        };
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            let delta = (i64::from(x.to_bits()) - i64::from(y.to_bits())).abs();
            assert!(delta <= 1, "lane {i}: {x} vs {y} differs by {delta} ULP");
            assert_eq!(pack_u8(*x), pack_u8(*y), "lane {i} packs differently");
        }
    }

    fn plane_state(w: u32, h: u32) -> DrawState {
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

    /// A no-op stencil test forces the generic tile loop without changing any pixel.
    fn plane_generic_state(mut st: DrawState) -> DrawState {
        st.stencil = StencilState {
            enabled: true,
            front: Default::default(),
            back: Default::default(),
        };
        st
    }

    fn render_plane(
        prog: &CompiledProgram,
        st: &DrawState,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
    ) -> (RenderTarget, Rasterizer) {
        let mut t = RenderTarget::new(w, h, true, true).expect("target");
        let mut raster = Rasterizer::new();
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
        (t, raster)
    }

    fn assert_pixels_close(a: &RenderTarget, b: &RenderTarget, max_diff: u8) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        let pa = a.primary_rgba8().expect("rgba8");
        let pb = b.primary_rgba8().expect("rgba8");
        for y in 0..a.height as usize {
            for x in 0..a.width as usize {
                let base = (y * a.width as usize + x) * 4;
                for c in 0..4 {
                    let (p, q) = (pa[base + c], pb[base + c]);
                    assert!(
                        p.abs_diff(q) <= max_diff,
                        "pixel ({x}, {y}) channel {c}: {p} vs {q}"
                    );
                }
            }
        }
    }

    fn assert_pixels_identical(a: &RenderTarget, b: &RenderTarget) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(a.primary_rgba8(), b.primary_rgba8());
    }

    const VS_PLANE_RECT: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_color;
varying vec2 v_uv;
varying vec4 v_color;
void main() { v_uv = a_uv; v_color = a_color; gl_Position = vec4(a_pos, 0.0, 2.0); }
"#;

    const FS_PLANE_RECT: &str = r#"
precision highp float;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    vec3 c = v_color.rgb * 0.7
        + vec3(v_uv.x, v_uv.y, gl_FragCoord.w * 0.5) * 0.2
        + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.002;
    gl_FragColor = vec4(c, v_color.a);
}
"#;

    fn plane_rect_verts(
        w: u32,
        h: u32,
        rect: (i32, i32, i32, i32),
        color: [f32; 4],
    ) -> [ClipVertex; 6] {
        let (x0, y0, x1, y1) = rect;
        let corner = |px: i32, py: i32| {
            let ndc_x = px as f32 / w as f32 * 2.0 - 1.0;
            let ndc_y = 1.0 - py as f32 / h as f32 * 2.0;
            let mut varyings = [0.0; MAX_VARYING_SLOTS];
            varyings[0] = px as f32 / w as f32;
            varyings[1] = py as f32 / h as f32;
            varyings[2..6].copy_from_slice(&color);
            ClipVertex {
                clip: [ndc_x * 2.0, ndc_y * 2.0, 0.0, 2.0],
                point_size: 1.0,
                varyings,
            }
        };
        [
            corner(x0, y0),
            corner(x1, y0),
            corner(x1, y1),
            corner(x0, y0),
            corner(x1, y1),
            corner(x0, y1),
        ]
    }

    /// Overlapping partial-tile rects like `sprite-batch`, with x-only and y-only
    /// varyings, `gl_FragCoord.xy`/`.w`, and `inv_w != 1`: the affine plane path must
    /// match the barycentric reference within one packed byte.
    #[test]
    pub(super) fn covered_affine_planes_match_barycentric_sprite_rects() {
        let prog =
            compile_and_link(VS_PLANE_RECT, FS_PLANE_RECT, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots as usize, 6);
        assert!(prog.fs.reflection.trivial.is_none());
        let (w, h) = (70u32, 50u32);
        let mut st = plane_state(w, h);
        // Odd viewport origin makes the tile grid unaligned to quads.
        st.viewport = Rect {
            x: 1,
            y: 1,
            w: 69,
            h: 49,
        };
        let mut verts = Vec::new();
        for (rect, color) in [
            ((18, 8, 44, 30), [0.9, 0.3, 0.2, 0.6]),
            ((4, 20, 26, 46), [0.2, 0.8, 0.3, 0.5]),
            ((28, 26, 52, 44), [0.3, 0.4, 0.9, 0.7]),
            ((58, 36, 68, 48), [0.8, 0.7, 0.2, 0.4]),
        ] {
            verts.extend_from_slice(&plane_rect_verts(w, h, rect, color));
        }
        let (fast, raster) = render_plane(&prog, &st, &verts, w, h);
        assert!(
            raster.direct_affine_quads > 0,
            "covered affine plane path not exercised"
        );
        let tri = &raster.tris[0];
        assert!(tri.affine_inv_inv_w() > 0.0);
        let mut base = [0.0; MAX_VARYING_SLOTS];
        let mut dx = [0.0; MAX_VARYING_SLOTS];
        let mut dy = [0.0; MAX_VARYING_SLOTS];
        let src = &raster.vary[tri.vary_base..tri.vary_base + 3 * 6];
        assert!(
            fill_affine_planes(
                &tri.edges(),
                tri.inv_area * tri.affine_inv_inv_w(),
                src,
                &mut base,
                &mut dx,
                &mut dy,
                0
            ),
            "rect varyings must stay single-axis for the plane path"
        );
        let (generic, _) = render_plane(&prog, &plane_generic_state(st), &verts, w, h);
        assert_pixels_close(&fast, &generic, 1);
    }

    const VS_PLANE_FULL: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 2.0); }
"#;

    const FS_PLANE_FULL: &str = r#"
precision highp float;
varying vec2 v_uv;
void main() {
    vec3 c = vec3(v_uv.x, v_uv.y, gl_FragCoord.w * 0.5) * 0.25
        + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.002;
    gl_FragColor = vec4(c, 1.0);
}
"#;

    /// A fullscreen quad like `ssr-raymarch` covering every tile, with x-only/y-only
    /// varyings and `gl_FragCoord.xy`/`.w` at `inv_w != 1`: the full-tile plane path
    /// must match the barycentric reference within one packed byte.
    #[test]
    pub(super) fn full_tile_planes_match_barycentric_fullscreen_quad() {
        let prog =
            compile_and_link(VS_PLANE_FULL, FS_PLANE_FULL, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots as usize, 2);
        assert!(prog.fs.reflection.trivial.is_none());
        let (w, h) = (96u32, 96u32);
        let st = plane_state(w, h);
        let corner = |cx: f32, cy: f32, u: f32, v: f32| {
            let mut varyings = [0.0; MAX_VARYING_SLOTS];
            varyings[0] = u;
            varyings[1] = v;
            ClipVertex {
                clip: [cx * 2.0, cy * 2.0, 0.0, 2.0],
                point_size: 1.0,
                varyings,
            }
        };
        // NDC (-1,-1), (3,-1), (-1,3) covers the whole viewport; u is x-only, v y-only.
        let verts = [
            corner(-1.0, -1.0, 0.0, 0.0),
            corner(3.0, -1.0, 2.0, 0.0),
            corner(-1.0, 3.0, 0.0, 2.0),
        ];
        let (fast, raster) = render_plane(&prog, &st, &verts, w, h);
        assert!(
            raster.direct_affine_quads > 0,
            "full-tile affine plane path not exercised"
        );
        let tri = &raster.tris[0];
        assert!(tri.affine_inv_inv_w() > 0.0);
        let mut base = [0.0; MAX_VARYING_SLOTS];
        let mut dx = [0.0; MAX_VARYING_SLOTS];
        let mut dy = [0.0; MAX_VARYING_SLOTS];
        let src = &raster.vary[tri.vary_base..tri.vary_base + 3 * 2];
        assert!(
            fill_affine_planes(
                &tri.edges(),
                tri.inv_area * tri.affine_inv_inv_w(),
                src,
                &mut base,
                &mut dx,
                &mut dy,
                0
            ),
            "fullscreen varyings must stay single-axis for the plane path"
        );
        let (generic, _) = render_plane(&prog, &plane_generic_state(st), &verts, w, h);
        assert_pixels_close(&fast, &generic, 1);
    }

    /// Negative control: a varying that depends on both axes makes `fill_affine_planes`
    /// decline, so the covered walk stays on the bit-exact barycentric path.
    #[test]
    pub(super) fn covered_affine_two_axis_varying_stays_barycentric() {
        let edges = [
            Edge {
                a: 0.0,
                b: -1.0,
                c: 0.0,
                top_left: false,
            },
            Edge {
                a: 0.0,
                b: 0.0,
                c: 0.0,
                top_left: false,
            },
            Edge {
                a: 1.0,
                b: 1.0,
                c: 0.0,
                top_left: false,
            },
        ];
        let mut base = [0.0; MAX_VARYING_SLOTS];
        let mut dx = [0.0; MAX_VARYING_SLOTS];
        let mut dy = [0.0; MAX_VARYING_SLOTS];
        // Gradients (1.0, 0.5): depends on both axes, so the plane path declines.
        assert!(!fill_affine_planes(
            &edges,
            1.0,
            &[0.5, 1.0, 0.5],
            &mut base,
            &mut dx,
            &mut dy,
            0
        ));
        // Gradients (1.0, 0.0): y cancels exactly, so the plane path accepts.
        assert!(fill_affine_planes(
            &edges,
            1.0,
            &[0.5, 1.0, 1.0],
            &mut base,
            &mut dx,
            &mut dy,
            0
        ));

        const VS_DIAG: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute float a_diag;
varying float v_diag;
void main() { v_diag = a_diag; gl_Position = vec4(a_pos, 0.0, 2.0); }
"#;
        const FS_DIAG: &str = r#"
precision highp float;
varying float v_diag;
void main() { gl_FragColor = vec4(v_diag, 0.25, gl_FragCoord.w * 0.5, 1.0); }
"#;
        let prog = compile_and_link(VS_DIAG, FS_DIAG, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 1);
        let (w, h) = (70u32, 50u32);
        let st = plane_state(w, h);
        let corner = |px: i32, py: i32| {
            let ndc_x = px as f32 / w as f32 * 2.0 - 1.0;
            let ndc_y = 1.0 - py as f32 / h as f32 * 2.0;
            let mut varyings = [0.0; MAX_VARYING_SLOTS];
            varyings[0] = ndc_x * 0.25 + ndc_y * 0.25 + 0.5;
            ClipVertex {
                clip: [ndc_x * 2.0, ndc_y * 2.0, 0.0, 2.0],
                point_size: 1.0,
                varyings,
            }
        };
        let verts = [
            corner(12, 8),
            corner(48, 8),
            corner(48, 40),
            corner(12, 8),
            corner(48, 40),
            corner(12, 40),
        ];
        let (fast, _) = render_plane(&prog, &st, &verts, w, h);
        let (generic, _) = render_plane(&prog, &plane_generic_state(st), &verts, w, h);
        assert_pixels_identical(&fast, &generic);
    }

    /// Negative control: reading `gl_FragCoord.z` sets `needs_z`, so a one-axis varying
    /// stays on the bit-exact barycentric path instead of the affine plane step.
    #[test]
    pub(super) fn covered_affine_needs_z_stays_barycentric() {
        const FS_Z: &str = r#"
precision highp float;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    vec3 c = v_color.rgb * 0.5
        + vec3(v_uv.x, v_uv.y, gl_FragCoord.z) * 0.2
        + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.002;
    gl_FragColor = vec4(c, v_color.a);
}
"#;
        let prog = compile_and_link(VS_PLANE_RECT, FS_Z, GlApi::WebGl2, &[]).expect("link");
        assert_ne!(
            prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z),
            0
        );
        let (w, h) = (70u32, 50u32);
        let st = plane_state(w, h);
        let verts = plane_rect_verts(w, h, (18, 8, 44, 30), [0.9, 0.3, 0.2, 0.6]);
        let (fast, _) = render_plane(&prog, &st, &verts, w, h);
        let (generic, _) = render_plane(&prog, &plane_generic_state(st), &verts, w, h);
        assert_pixels_identical(&fast, &generic);
    }

    /// Negative controls for the full-tile plane path: a two-axis varying and a
    /// `gl_FragCoord.z` read each keep the bit-exact barycentric strips.
    #[test]
    pub(super) fn full_tile_declines_plane_path_for_two_axis_and_depth() {
        const VS_DIAG_FULL: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute float a_diag;
varying float v_diag;
void main() { v_diag = a_diag; gl_Position = vec4(a_pos, 0.0, 2.0); }
"#;
        const FS_DIAG_FULL: &str = r#"
precision highp float;
varying float v_diag;
void main() { gl_FragColor = vec4(v_diag, 0.25, gl_FragCoord.w * 0.5, 1.0); }
"#;
        const FS_Z_FULL: &str = r#"
precision highp float;
varying vec2 v_uv;
void main() {
    vec3 c = vec3(v_uv.x, v_uv.y, gl_FragCoord.z) * 0.25
        + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.002;
    gl_FragColor = vec4(c, 1.0);
}
"#;
        let (w, h) = (96u32, 96u32);
        let st = plane_state(w, h);
        let corner = |cx: f32, cy: f32, varyings: [f32; MAX_VARYING_SLOTS]| ClipVertex {
            clip: [cx * 2.0, cy * 2.0, 0.0, 2.0],
            point_size: 1.0,
            varyings,
        };
        // NDC (-1,-1), (3,-1), (-1,3) covers every tile.
        let mut diag = [0.0; MAX_VARYING_SLOTS];
        let diag_verts = [
            {
                diag[0] = -0.5;
                corner(-1.0, -1.0, diag)
            },
            {
                diag[0] = 0.9;
                corner(3.0, -1.0, diag)
            },
            {
                diag[0] = 0.3;
                corner(-1.0, 3.0, diag)
            },
        ];
        let diag_prog =
            compile_and_link(VS_DIAG_FULL, FS_DIAG_FULL, GlApi::WebGl2, &[]).expect("link");
        let (fast, _) = render_plane(&diag_prog, &st, &diag_verts, w, h);
        let (generic, _) = render_plane(&diag_prog, &plane_generic_state(st), &diag_verts, w, h);
        assert_pixels_identical(&fast, &generic);

        let mut uv = [0.0; MAX_VARYING_SLOTS];
        let z_verts = [
            {
                uv[0] = 0.0;
                uv[1] = 0.0;
                corner(-1.0, -1.0, uv)
            },
            {
                uv[0] = 2.0;
                uv[1] = 0.0;
                corner(3.0, -1.0, uv)
            },
            {
                uv[0] = 0.0;
                uv[1] = 2.0;
                corner(-1.0, 3.0, uv)
            },
        ];
        let z_prog = compile_and_link(VS_PLANE_FULL, FS_Z_FULL, GlApi::WebGl2, &[]).expect("link");
        assert_ne!(
            z_prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z),
            0
        );
        let (fast, _) = render_plane(&z_prog, &st, &z_verts, w, h);
        let (generic, _) = render_plane(&z_prog, &plane_generic_state(st), &z_verts, w, h);
        assert_pixels_identical(&fast, &generic);
    }

    const VS_PERSPECTIVE_V: &str = r#"#version 300 es
precision highp float;
in vec4 a_clip;
in vec3 a_v;
out vec3 v;
void main() { v = a_v; gl_Position = a_clip; }
"#;

    const FS_PERSPECTIVE_V: &str = r#"#version 300 es
precision highp float;
in vec3 v;
out vec4 fragColor;
void main() {
    fragColor = vec4(v.r * v.r, v.g * 0.7 + v.b * 0.3, v.b, 1.0);
}
"#;

    const VS_FLAT_ID: &str = r#"#version 300 es
precision highp float;
precision highp int;
in vec4 a_clip;
in float a_id;
flat out int vId;
void main() { vId = int(a_id + 0.5); gl_Position = a_clip; }
"#;

    const FS_FLAT_ID: &str = r#"#version 300 es
precision highp float;
precision highp int;
flat in int vId;
out vec4 fragColor;
void main() {
    int id = vId;
    fragColor = vec4(
        float(id & 255) / 255.0,
        float((id >> 8) & 255) / 255.0,
        float((id >> 16) & 255) / 255.0,
        1.0);
}
"#;

    fn ndc_vertex(ndc_x: f32, ndc_y: f32, clip_w: f32, v: [f32; 4]) -> ClipVertex {
        let mut varyings = [0.0; MAX_VARYING_SLOTS];
        varyings[0..4].copy_from_slice(&v);
        ClipVertex {
            clip: [ndc_x * clip_w, ndc_y * clip_w, 0.0, clip_w],
            point_size: 1.0,
            varyings,
        }
    }

    fn screen_vertex(w: u32, h: u32, px: f32, py: f32, clip_w: f32, v: [f32; 4]) -> ClipVertex {
        let ndc_x = px / w as f32 * 2.0 - 1.0;
        let ndc_y = 1.0 - py / h as f32 * 2.0;
        ndc_vertex(ndc_x, ndc_y, clip_w, v)
    }

    #[derive(Clone, Copy)]
    struct VrsOpts {
        f32_target: bool,
        depth_test: bool,
        vrs: bool,
        force_generic: bool,
    }

    fn render_persp_vrs(
        prog: &CompiledProgram,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        state: DrawState,
        opts: VrsOpts,
    ) -> (RenderTarget, usize) {
        let mut t = if opts.f32_target {
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).expect("target")
        } else {
            RenderTarget::new(w, h, opts.depth_test, false).expect("target")
        };
        let mut st = state;
        if opts.depth_test {
            st.depth = DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Lequal,
                ..DepthState::default()
            };
            t.clear_depth(1.0, true, None);
        }
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(opts.vrs);
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        r.force_vrs_generic = opts.force_generic;
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        (t, r.vrs_quads_pushed)
    }

    fn vrs_draw_state(w: u32, h: u32) -> DrawState {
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

    fn assert_rgba8_bits_equal(a: &RenderTarget, b: &RenderTarget) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(
            a.primary_rgba8().expect("rgba8"),
            b.primary_rgba8().expect("rgba8")
        );
    }

    fn assert_rgba32f_bits_equal(a: &RenderTarget, b: &RenderTarget) {
        let ColorPlane::Rgba32F(pa) = a.colors[0].as_ref().expect("plane a") else {
            panic!("expected Rgba32F target");
        };
        let ColorPlane::Rgba32F(pb) = b.colors[0].as_ref().expect("plane b") else {
            panic!("expected Rgba32F target");
        };
        assert_eq!(pa.len(), pb.len());
        for (i, (x, y)) in pa.iter().zip(pb.iter()).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "lane {i}: {x} vs {y}");
        }
    }

    /// A perspective triangle covering whole aligned tiles takes the covered barycentric VRS
    /// strip; RGBA8 and Rgba32F output must stay bit-identical to the generic VRS walk.
    #[test]
    pub(super) fn perspective_covered_tile_vrs_matches_generic_vrs() {
        let prog =
            compile_and_link(VS_PERSPECTIVE_V, FS_PERSPECTIVE_V, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 3);
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = [
            ndc_vertex(-3.0, -3.0, 1.0, [0.15, 0.35, 0.75, 0.0]),
            ndc_vertex(6.0, -3.0, 1.7, [0.85, 0.55, 0.25, 0.0]),
            ndc_vertex(-3.0, 6.0, 1.4, [0.45, 0.95, 0.65, 0.0]),
        ];
        for f32_target in [false, true] {
            let opts = VrsOpts {
                f32_target,
                depth_test: false,
                vrs: true,
                force_generic: false,
            };
            let (fast, pushed) = render_persp_vrs(&prog, &verts, w, h, st, opts);
            let (reference, ref_pushed) = render_persp_vrs(
                &prog,
                &verts,
                w,
                h,
                st,
                VrsOpts {
                    force_generic: true,
                    ..opts
                },
            );
            assert_eq!(pushed, (w * h / 4) as usize, "every quad must shade once");
            assert_eq!(pushed, ref_pushed);
            if f32_target {
                assert_rgba32f_bits_equal(&fast, &reference);
            } else {
                assert_rgba8_bits_equal(&fast, &reference);
            }
        }
    }

    /// An affine covered tile whose varying depends on both axes declines the plane strip and
    /// still matches the generic VRS walk bit for bit.
    #[test]
    pub(super) fn covered_affine_declined_tile_takes_barycentric_vrs_strip() {
        let prog =
            compile_and_link(VS_PERSPECTIVE_V, FS_PERSPECTIVE_V, GlApi::WebGl2, &[]).expect("link");
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = [
            ndc_vertex(-3.0, -3.0, 1.0, [0.1, 0.2, 0.3, 0.0]),
            ndc_vertex(6.0, -3.0, 1.0, [0.9, 0.4, 0.7, 0.0]),
            ndc_vertex(-3.0, 6.0, 1.0, [0.3, 0.8, 0.5, 0.0]),
        ];
        let opts = VrsOpts {
            f32_target: false,
            depth_test: false,
            vrs: true,
            force_generic: false,
        };
        let (fast, pushed) = render_persp_vrs(&prog, &verts, w, h, st, opts);
        let (reference, ref_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                force_generic: true,
                ..opts
            },
        );
        assert_eq!(pushed, (w * h / 4) as usize);
        assert_eq!(pushed, ref_pushed);
        assert_rgba8_bits_equal(&fast, &reference);
    }

    /// A small perspective triangle with partial edge quads must match the depth-tested VRS
    /// path bit for bit across both walkers.
    #[test]
    pub(super) fn small_perspective_triangle_vrs_matches_depth_tested_vrs() {
        let prog =
            compile_and_link(VS_PERSPECTIVE_V, FS_PERSPECTIVE_V, GlApi::WebGl2, &[]).expect("link");
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = [
            screen_vertex(w, h, 12.0, 10.0, 1.0, [0.2, 0.4, 0.6, 0.0]),
            screen_vertex(w, h, 50.0, 18.0, 1.7, [0.8, 0.3, 0.5, 0.0]),
            screen_vertex(w, h, 20.0, 46.0, 1.3, [0.4, 0.9, 0.2, 0.0]),
        ];
        let (untested, untested_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: false,
                vrs: true,
                force_generic: false,
            },
        );
        let (tested, tested_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: true,
                vrs: true,
                force_generic: false,
            },
        );
        assert!(untested_pushed > 0, "small triangle must queue VRS quads");
        assert_eq!(untested_pushed, tested_pushed);
        assert_rgba8_bits_equal(&untested, &tested);
    }

    fn flat_id_verts(w: u32, h: u32) -> Vec<ClipVertex> {
        let id7 = f32::from_bits(7);
        let id300 = f32::from_bits(300);
        vec![
            screen_vertex(w, h, 10.0, 8.0, 1.0, [id7, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 44.0, 12.0, 1.6, [id7, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 16.0, 40.0, 1.3, [id7, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 24.0, 16.0, 1.2, [id300, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 58.0, 22.0, 1.8, [id300, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 30.0, 50.0, 1.4, [id300, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 4.0, 30.0, 1.1, [70000.0, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 40.0, 44.0, 1.5, [70000.0, 0.0, 0.0, 0.0]),
            screen_vertex(w, h, 8.0, 58.0, 1.25, [70000.0, 0.0, 0.0, 0.0]),
        ]
    }

    /// Flat varying IDs like `picking-id-int`: the flat-only fast path skips barycentric
    /// weights yet matches the generic VRS walk bit for bit across partial edge quads and
    /// multiple overlapping triangles in one tile.
    #[test]
    pub(super) fn flat_perspective_varying_vrs_matches_generic_vrs() {
        let prog = compile_and_link(VS_FLAT_ID, FS_FLAT_ID, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 1);
        assert_eq!(prog.flat_varying_mask & 1, 1);
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = flat_id_verts(w, h);
        let opts = VrsOpts {
            f32_target: false,
            depth_test: false,
            vrs: true,
            force_generic: false,
        };
        let (fast, pushed) = render_persp_vrs(&prog, &verts, w, h, st, opts);
        let (reference, ref_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                force_generic: true,
                ..opts
            },
        );
        assert!(pushed > 0, "flat VRS draw must queue quad centres");
        assert_eq!(pushed, ref_pushed);
        assert_rgba8_bits_equal(&fast, &reference);
        let pixels = fast.primary_rgba8().expect("rgba8");
        assert!(pixels.chunks_exact(4).any(|p| p == [7, 0, 0, 255]));
        assert!(pixels.chunks_exact(4).any(|p| p == [44, 1, 0, 255]));
    }

    /// Depth-tested flat VRS draws exercise the staged flat-slot finish and must stay
    /// bit-identical to the per-pixel path because every covered pixel gets the same value.
    #[test]
    pub(super) fn depth_tested_flat_vrs_matches_per_pixel() {
        let prog = compile_and_link(VS_FLAT_ID, FS_FLAT_ID, GlApi::WebGl2, &[]).expect("link");
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = flat_id_verts(w, h);
        let (vrs, pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: true,
                vrs: true,
                force_generic: false,
            },
        );
        let (exact, exact_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: true,
                vrs: false,
                force_generic: false,
            },
        );
        assert!(pushed > 0, "depth-tested flat VRS must queue quad centres");
        assert_eq!(exact_pushed, 0);
        assert_rgba8_bits_equal(&vrs, &exact);
    }

    /// Negative control: an odd tile origin disqualifies the aligned covered strip even when
    /// the triangle covers the tile, while an aligned tile still qualifies.
    #[test]
    pub(super) fn odd_tile_origin_disqualifies_covered_vrs_strip() {
        let tri = PreparedTri {
            pos: [[-10.0, -10.0], [100.0, -10.0], [-10.0, 100.0]],
            z: [0.0; 3],
            inv_w: [1.0, 1.5, 1.25],
            inv_area: 1.0,
            depth_bias: 0.0,
            min: [-10, -10],
            max: [100, 100],
            front_facing: true,
            inv_inv_w: 0.0,
            vary_base: 0,
        };
        let clip = Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 64,
        };
        let aligned = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        assert!(untested_vrs_full_row(&tri, aligned, clip, 64, 64));
        let odd_x = Rect {
            x: 1,
            y: 0,
            w: 32,
            h: 32,
        };
        let odd_y = Rect {
            x: 0,
            y: 1,
            w: 32,
            h: 32,
        };
        assert!(tri_covers_tile(&tri, odd_x, clip, 64, 64));
        assert!(!untested_vrs_full_row(&tri, odd_x, clip, 64, 64));
        assert!(!untested_vrs_full_row(&tri, odd_y, clip, 64, 64));
        let partial_clip = Rect {
            x: 0,
            y: 0,
            w: 31,
            h: 32,
        };
        assert!(!untested_vrs_full_row(&tri, aligned, partial_clip, 64, 64));
    }

    /// Negative control: reading `gl_FragCoord.z` disables VRS entirely, so the covered
    /// strip cannot run and the VRS toggle stays bit-identical to the per-pixel draw.
    #[test]
    pub(super) fn frag_coord_z_never_enters_covered_vrs_strip() {
        const FS_FRAG_Z: &str = r#"#version 300 es
precision highp float;
in vec3 v;
out vec4 fragColor;
void main() {
    fragColor = vec4(v.r, v.g, gl_FragCoord.z * 0.5, 1.0);
}
"#;
        let prog = compile_and_link(VS_PERSPECTIVE_V, FS_FRAG_Z, GlApi::WebGl2, &[]).expect("link");
        assert_ne!(
            prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z),
            0
        );
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = [
            ndc_vertex(-3.0, -3.0, 1.0, [0.15, 0.35, 0.75, 0.0]),
            ndc_vertex(6.0, -3.0, 1.7, [0.85, 0.55, 0.25, 0.0]),
            ndc_vertex(-3.0, 6.0, 1.4, [0.45, 0.95, 0.65, 0.0]),
        ];
        let (vrs, pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: false,
                vrs: true,
                force_generic: false,
            },
        );
        let (exact, exact_pushed) = render_persp_vrs(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: false,
                vrs: false,
                force_generic: false,
            },
        );
        assert_eq!(pushed, 0, "gl_FragCoord.z must keep VRS off");
        assert_eq!(exact_pushed, 0);
        assert_rgba8_bits_equal(&vrs, &exact);
    }

    const PICK_VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
layout(location = 0) in vec3 aPos;
layout(location = 1) in mat4 instanceMatrix;
layout(location = 5) in float aId;
uniform mat4 uMvp;
flat out int vId;
void main() {
  vId = int(aId + 0.5);
  gl_Position = uMvp * instanceMatrix * vec4(aPos, 1.0);
}"#;

    const PICK_FS: &str = r#"#version 300 es
precision highp float;
precision highp int;
flat in int vId;
out vec4 fragColor;
void main() {
  int id = vId;
  fragColor = vec4(
    float(id & 255) / 255.0,
    float((id >> 8) & 255) / 255.0,
    float((id >> 16) & 255) / 255.0,
    1.0);
}"#;

    fn render_persp_vrs_raster(
        prog: &CompiledProgram,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        state: DrawState,
        opts: VrsOpts,
    ) -> (RenderTarget, Rasterizer) {
        let mut t = RenderTarget::new(w, h, opts.depth_test, false).expect("target");
        let mut st = state;
        if opts.depth_test {
            st.depth = DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Lequal,
                ..DepthState::default()
            };
            t.clear_depth(1.0, true, None);
        }
        let mut r = Rasterizer::new();
        r.set_vrs_2x2(opts.vrs);
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        r.force_vrs_generic = opts.force_generic;
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        (t, r)
    }

    /// Picking-id-int-style flat perspective triangles satisfy the flat-only VRS predicate,
    /// so the flat VRS walk handles them instead of the generic barycentric walk.
    #[test]
    pub(super) fn picking_id_flat_varying_satisfies_flat_only_predicate() {
        let prog = compile_and_link(PICK_VS, PICK_FS, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 1);
        assert_eq!(prog.flat_varying_mask & 1, 1);
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = flat_id_verts(w, h);
        let (_, raster) = render_persp_vrs_raster(
            &prog,
            &verts,
            w,
            h,
            st,
            VrsOpts {
                f32_target: false,
                depth_test: false,
                vrs: true,
                force_generic: false,
            },
        );
        assert!(!raster.tris.is_empty());
        for tri in &raster.tris {
            let src = &raster.vary[tri.vary_base..tri.vary_base + 3];
            assert!(
                untested_vrs_flat_only_impl(tri, src, 1, prog.flat_varying_mask),
                "flat-only predicate rejected picking-like triangle"
            );
        }
    }

    const VS_COVER_FINE: &str = r#"#version 300 es
precision highp float;
in vec4 a_clip;
in vec3 a_v;
out vec3 vA;
out vec3 vB;
out vec4 vC;
void main() {
  vA = a_v;
  vB = a_v * 0.5 + 0.25;
  vC = vec4(a_v, 1.0);
  gl_Position = a_clip;
}"#;

    const FS_COVER_FINE: &str = r#"#version 300 es
precision highp float;
in vec3 vA;
in vec3 vB;
in vec4 vC;
out vec4 fragColor;
void main() {
  vec3 c = vA * 0.4 + vB * 0.3 + vC.rgb * 0.2
    + vec3(gl_FragCoord.x, gl_FragCoord.y, gl_FragCoord.w * 0.25) * 0.002;
  fragColor = vec4(c, vC.a);
}"#;

    const FS_COVER_FINE_Z: &str = r#"#version 300 es
precision highp float;
in vec3 vA;
in vec4 vC;
out vec4 fragColor;
void main() {
  vec3 c = vec3(vA.r, vA.g, gl_FragCoord.z) * 0.5
    + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.002;
  fragColor = vec4(c, vC.a);
}"#;

    const VS_COVER_FINE_FLAT: &str = r#"#version 300 es
precision highp float;
in vec4 a_clip;
in vec3 a_v;
flat out vec4 vFlat;
out vec3 vSmooth;
void main() {
  vFlat = vec4(a_v, 1.0);
  vSmooth = a_v * 0.75;
  gl_Position = a_clip;
}"#;

    const FS_COVER_FINE_FLAT: &str = r#"#version 300 es
precision highp float;
flat in vec4 vFlat;
in vec3 vSmooth;
out vec4 fragColor;
void main() {
  vec3 c = vFlat.rgb * 0.5 + vSmooth * 0.3
    + vec3(gl_FragCoord.x, gl_FragCoord.y, 0.0) * 0.001;
  fragColor = vec4(c, vFlat.a);
}"#;

    fn fine_clip_vertex(ndc_x: f32, ndc_y: f32, clip_w: f32, v: &[f32]) -> ClipVertex {
        let mut varyings = [0.0; MAX_VARYING_SLOTS];
        varyings[..v.len()].copy_from_slice(v);
        ClipVertex {
            clip: [ndc_x * clip_w, ndc_y * clip_w, 0.0, clip_w],
            point_size: 1.0,
            varyings,
        }
    }

    /// A full-viewport perspective triangle whose varyings and `clip.w` vary across the
    /// screen; it covers every aligned 32x32 tile.
    fn fine_covered_triangle(flat: bool) -> [ClipVertex; 3] {
        let corners = [
            (-3.0f32, -3.0f32, 1.0f32),
            (6.0, -3.0, 1.7),
            (-3.0, 6.0, 1.4),
        ];
        let mut out = [ClipVertex {
            clip: [0.0; 4],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        }; 3];
        for (i, &(x, y, w)) in corners.iter().enumerate() {
            let t = i as f32;
            let base = [0.15 + 0.3 * t, 0.35 + 0.2 * t, 0.75 - 0.15 * t];
            let mut v = [0.0; 10];
            if flat {
                v[0..3].copy_from_slice(&base);
                v[3] = 1.0;
                v[4..7].copy_from_slice(&[0.3 + 0.2 * t, 0.5, 0.7 - 0.1 * t]);
                out[i] = fine_clip_vertex(x, y, w, &v[..7]);
            } else {
                v[0..3].copy_from_slice(&base);
                v[3..6].copy_from_slice(&[
                    base[0] * 0.5 + 0.25,
                    base[1] * 0.5 + 0.25,
                    base[2] * 0.5 + 0.25,
                ]);
                v[6..10].copy_from_slice(&[base[0], base[1], base[2], 1.0]);
                out[i] = fine_clip_vertex(x, y, w, &v);
            }
        }
        out
    }

    fn render_fine_reference(
        prog: &CompiledProgram,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        state: DrawState,
        untiled: bool,
    ) -> RenderTarget {
        let mut t = RenderTarget::new(w, h, false, false).expect("target");
        let mut r = Rasterizer::new();
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        r.set_force_untiled(untiled);
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            &state,
            &mut t,
            &mut vm,
        );
        t
    }

    fn render_fine_direct(
        prog: &CompiledProgram,
        verts: &[ClipVertex],
        w: u32,
        h: u32,
        state: DrawState,
    ) -> RenderTarget {
        let mut t = RenderTarget::new(w, h, false, false).expect("target");
        let mut r = Rasterizer::new();
        r.set_force_vm(true);
        r.set_front_to_back_sort(false);
        let mut vm = ShaderVm::new();
        r.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            &state,
            &mut t,
            &mut vm,
        );
        t
    }

    /// Covered aligned perspective tiles with `gl_FragCoord.xy`/`.w` (no VRS, no affine
    /// `inv_w`) take the fine covered barycentric strip and stay bit-identical to the
    /// generic untiled reference.
    #[test]
    pub(super) fn covered_fine_barycentric_matches_untiled_frag_coord() {
        let prog =
            compile_and_link(VS_COVER_FINE, FS_COVER_FINE, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 10);
        assert_ne!(prog.fs.reflection.builtin_mask & FRAG_COORD_XY_MASK, 0);
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = fine_covered_triangle(false);
        let fast = render_fine_direct(&prog, &verts, w, h, st);
        let reference = render_fine_reference(&prog, &verts, w, h, st, true);
        assert_rgba8_bits_equal(&fast, &reference);
    }

    /// A flat varying alongside a smooth perspective varying stays bit-identical through
    /// the fine covered strip, exercising the direct flat-slot splat path.
    #[test]
    pub(super) fn covered_fine_barycentric_flat_varying_matches_untiled() {
        let prog = compile_and_link(VS_COVER_FINE_FLAT, FS_COVER_FINE_FLAT, GlApi::WebGl2, &[])
            .expect("link");
        assert_eq!(prog.total_varying_slots, 7);
        assert_eq!(prog.flat_varying_mask & 0xF, 0xF);
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = fine_covered_triangle(true);
        let fast = render_fine_direct(&prog, &verts, w, h, st);
        let reference = render_fine_reference(&prog, &verts, w, h, st, true);
        assert_rgba8_bits_equal(&fast, &reference);
    }

    /// Reading `gl_FragCoord.z` sets `needs_z` on the fine covered strip; depth interpolation
    /// must still match the generic reference bit for bit.
    #[test]
    pub(super) fn covered_fine_barycentric_needs_z_matches_untiled() {
        let prog =
            compile_and_link(VS_COVER_FINE, FS_COVER_FINE_Z, GlApi::WebGl2, &[]).expect("link");
        assert_eq!(prog.total_varying_slots, 7);
        assert_ne!(
            prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z),
            0
        );
        let (w, h) = (64u32, 64u32);
        let st = vrs_draw_state(w, h);
        let verts = fine_covered_triangle(false);
        let fast = render_fine_direct(&prog, &verts, w, h, st);
        let reference = render_fine_reference(&prog, &verts, w, h, st, true);
        assert_rgba8_bits_equal(&fast, &reference);
    }

    /// Negative control: an odd tile origin disqualifies the aligned fine covered strip and
    /// the existing covered full-tile path remains bit-identical to the generic reference.
    #[test]
    pub(super) fn covered_fine_barycentric_odd_tile_origin_matches_untiled() {
        let prog =
            compile_and_link(VS_COVER_FINE, FS_COVER_FINE, GlApi::WebGl2, &[]).expect("link");
        let (w, h) = (64u32, 64u32);
        let st = DrawState {
            viewport: Rect {
                x: 1,
                y: 1,
                w: 63,
                h: 63,
            },
            ..DrawState::default()
        };
        let verts = fine_covered_triangle(false);
        let fast = render_fine_direct(&prog, &verts, w, h, st);
        let reference = render_fine_reference(&prog, &verts, w, h, st, true);
        assert_rgba8_bits_equal(&fast, &reference);
    }
}
