// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Fills `base + dx*x + dy*y` for an affine triangle's varyings. Near-zero gradients
/// from f32 cancellation snap to `0.0`, keeping a constant scanline bit-identical across
/// x. Returns true when every varying depends on at most one axis, so plane rounding
/// stays compatible with the generic barycentric VRS path's 1-ULP result elsewhere.
#[inline(always)]
fn fill_affine_planes(
    edges: &[Edge; 3],
    scale: f32,
    src: &[f32],
    base: &mut [f32; MAX_VARYING_SLOTS],
    dx: &mut [f32; MAX_VARYING_SLOTS],
    dy: &mut [f32; MAX_VARYING_SLOTS],
) -> bool {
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
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let affine = tri.inv_inv_w > 0.0;
        if self.vrs {
            // Affine VRS draws step varyings as a screen-space plane and pack a full
            // tile row of 16 quads; non-affine draws keep the per-quad walk below.
            if affine && !self.needs_z {
                let covers_tile = tri_covers_tile(tri, tile, ctx.clip, width, height);
                let full_row = covers_tile && (tile.x & 1) == 0 && (tile.y & 1) == 0;
                let code = usize::from(full_row);
                if UNTESTED_VRS_AFFINE[code](self, tri, tile, x0, y0, x1, y1) {
                    return;
                }
            }
        } else {
            // The full-tile strip writes batch slots directly, so it cannot carry VRS quads.
            let covers_tile = tri_covers_tile(tri, tile, ctx.clip, width, height);
            let covered = covers_tile || (affine && box_interior(tri, x0, y0, x1, y1));
            // Only an affine strip needs the covered walk; non-affine or depth-reading
            // covered tiles keep the generic quad loop or the full-tile walk.
            let simple = ctx.vary_stride == 0 && !self.needs_z;
            let edges = tri.edges();
            let exact_axis = affine && !simple && edges[0].b == 0.0 && edges[2].a == 0.0;
            let affine_strip = exact_axis || (affine && !self.needs_z);
            let call_affine = covered && affine_strip;
            if call_affine || covers_tile {
                let code = usize::from(!call_affine);
                UNTESTED_COVERED[code](self, tri, tile);
                return;
            }
        }
        // A queued batch from another triangle with a different facing flushes once here,
        // so the quad loop needs no per-quad facing check.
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
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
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
                let xs = quad_xs(qx, &self.zless);
                let e0 = xs.mul(ea[0]).add(ey[0]);
                let e1 = xs.mul(ea[1]).add(ey[1]);
                let e2 = xs.mul(ea[2]).add(ey[2]);
                let c0 = e0.ge(eth[0]);
                let c1 = e1.ge(eth[1]);
                let c2 = e2.ge(eth[2]);
                let cov = c0.and(c1).and(c2);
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
                            interp_depth_lane(&zc, w1, w2, bias)
                        } else {
                            zero
                        };
                        if vrs {
                            self.push_vrs_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
                        } else {
                            self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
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
        self.finish_staged_vrs(tri);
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
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let covers_tile = rect_covers_tile(tri, tile, ctx.clip, width, height);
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
            fill_affine_planes(&edges, scale, src, affine_base, affine_dx, affine_dy)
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
                    } else {
                        self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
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
            fill_affine_planes(&edges, scale, src, affine_base, affine_dx, affine_dy)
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
            fill_affine_planes(&edges, scale, src, affine_base, affine_dx, affine_dy)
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
            ..
        } = &mut *self.batch;
        if lo == 0 && len == 4 {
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

    /// Covered affine fast path for `tile_tri_opaque_untested`: the caller proved every
    /// sample in the clipped box passes every fill rule and `inv_w` is constant, so each
    /// edge weight is linear in the quad sample coordinates. Row-only weights hoist one
    /// per-varying row term; the remaining weights step per quad in the generic order.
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
        let is_rect = tri.is_rect();
        let need_inv_w = self.need_inv_w;
        let zero = self.zless.zero;
        let edges = tri.edges();
        let skip_w_scale = need_inv_w && tri.inv_w[0] == 1.0;
        let needs_z = self.needs_z;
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
                        affine_row[i] = Lane4::splat_f32(affine_base[i])
                            .add(Lane4::splat_f32(affine_dx[i]).mul(pw1));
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
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    for i in 0..stride {
                        affine_row[i] = Lane4::splat_f32(affine_dy[i]).mul(pw2);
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
        self.queue_fine_quad(tri, qx, qy, cov_bits, cov_bits, w1, w2, z, src);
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
        self.tile_tri_opaque_untested_full_general(tri, tile);
    }

    /// General full-tile untested strips: depth, varyings, or builtins are present.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_full_general(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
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
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        // The binner always appends `3 * vary_stride` interleaved varying values.
        let vary = self.vary;
        let base = tri.vary_base;
        let stride = ctx.vary_stride;
        let Some(src) = vary.get(base..base + 3 * stride) else {
            return;
        };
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
    use crate::target::{ColorFormat, ColorPlane, DepthState};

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

    const VS_AFFINE_V: &str = r#"
#version 300 es
precision highp float;
in vec2 a_pos;
in float a_v;
out float v;
void main() { v = a_v; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_AFFINE_V: &str = r#"
#version 300 es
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
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            let delta = (i64::from(x.to_bits()) - i64::from(y.to_bits())).abs();
            assert!(delta <= 1, "lane {i}: {x} vs {y} differs by {delta} ULP");
            assert_eq!(pack_u8(*x), pack_u8(*y), "lane {i} packs differently");
        }
    }
}
