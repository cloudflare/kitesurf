// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

struct EdgeLanes {
    ea: [Lane4; 3],
    eb: [Lane4; 3],
    ec: [Lane4; 3],
    eth: [Lane4; 3],
}

#[inline(always)]
fn edge_lanes(edges: &[Edge; 3]) -> EdgeLanes {
    let e = *edges;
    EdgeLanes {
        ea: e.map(|v| Lane4::splat_f32(v.a)),
        eb: e.map(|v| Lane4::splat_f32(v.b)),
        ec: e.map(|v| Lane4::splat_f32(v.c)),
        eth: edge_thresholds(edges),
    }
}

#[inline(always)]
fn quad_ey(eb: &[Lane4; 3], ec: &[Lane4; 3], ys: Lane4) -> [Lane4; 3] {
    [
        eb[0].mul(ys).add(ec[0]),
        eb[1].mul(ys).add(ec[1]),
        eb[2].mul(ys).add(ec[2]),
    ]
}

#[inline(always)]
fn edge_cov(ea: &[Lane4; 3], eth: &[Lane4; 3], xs: Lane4, ey: &[Lane4; 3]) -> (Lane4, Lane4, u32) {
    let e0 = xs.mul(ea[0]).add(ey[0]);
    let e1 = xs.mul(ea[1]).add(ey[1]);
    let e2 = xs.mul(ea[2]).add(ey[2]);
    let cov = e0.ge(eth[0]).and(e1.ge(eth[1])).and(e2.ge(eth[2]));
    (e0, e2, cov.bitmask())
}

#[inline(always)]
pub(super) fn clip_cov_bits(
    mut cov_bits: u32,
    qx: i32,
    qy: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> u32 {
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
    cov_bits
}

/// Splats the triangle's three edge equations into the per-triangle `zless` home that
/// the fine quad queue reads its constants from.
#[inline(always)]
fn zless_edges(zless: &mut ZlessTri, edges: &[Edge; 3]) {
    let e = *edges;
    zless.ea = e.map(|v| Lane4::splat_f32(v.a));
    zless.eb = e.map(|v| Lane4::splat_f32(v.b));
    zless.ec = e.map(|v| Lane4::splat_f32(v.c));
}

impl<'a> Raster<'a> {
    /// Walks the clipped box's 2x2 quads with edge coverage, handing every covered quad's
    /// mask and its `(e0, e2)` edge values to `sink`. Sample points are half-integers, so
    /// adding 2.0 is exact: no edge drift.
    #[inline(always)]
    fn scan_edge_quads<S: FnMut(&mut Self, i32, i32, u32, Lane4, Lane4)>(
        &mut self,
        edges: &[Edge; 3],
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        mut sink: S,
    ) {
        let EdgeLanes { ea, eb, ec, eth } = edge_lanes(edges);
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        let mut rows = ((y1 - qy + 1) / 2) as u32;
        while rows != 0 {
            let ys = quad_ys(qy, &self.zless);
            let ey = quad_ey(&eb, &ec, ys);
            let mut qx = x_start;
            loop {
                let xs = quad_xs(qx, &self.zless);
                let (e0, e2, mut cov_bits) = edge_cov(&ea, &eth, xs, &ey);
                if cov_bits != 0 {
                    cov_bits = clip_cov_bits(cov_bits, qx, qy, x0, y0, x1, y1);
                    if cov_bits != 0 {
                        sink(self, qx, qy, cov_bits, e0, e2);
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

    /// Untested sibling of `tile_tri_opaque_zless`: no depth test or stencil, so opaque
    /// draws skip the per-pixel test; fast-blend draws also reach here and still read
    /// the loaded tile. A provably interior tile writes every quad straight-line;
    /// boundary tiles keep the generic per-quad coverage.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let ctx = self.ctx;
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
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
        if covers_tile {
            self.tile_tri_opaque_untested_full(tri, tile);
            return;
        }
        // A queued batch from another triangle with a different facing flushes once here,
        // so the quad loop needs no per-quad facing check.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        self.tile_tri_opaque_untested_quads(tri, tile, x0, y0, x1, y1);
    }

    /// Generic quad walk for untested draws: every non-full tile, covered or not, takes
    /// the per-quad edge coverage. Kept out of the dispatcher so its register pressure
    /// cannot spill the loop across its batch queue call.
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
        // No depth test, so a same-quad flush is unnecessary: the flush commits queued
        // quads in order, which keeps painter's order.
        self.scan_edge_quads(&tri.edges(), x0, y0, x1, y1, |r, qx, qy, cov, e0, e2| {
            let w1 = e2.mul(inv_area);
            let w2 = e0.mul(inv_area);
            let z = if needs_z {
                interp_depth_lane(&r.zless.zc, w1, w2, r.zless.bias)
            } else {
                zero
            };
            let rows = quad_row_mask(qy, tile.y, cov);
            r.queue_fine_quad_inline(tri, qx, qy, cov, cov, w1, w2, z, rows, src);
        });
    }

    /// Untested walk for a collapsed rect: every pixel inside its integer bounds is
    /// covered. Rect triangles are gone from the binner, so this only keeps the entry
    /// point alive for the generic tile loop's `is_rect` branch.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_untested_rect(&mut self, tri: &PreparedTri, tile: Rect) {
        self.tile_tri_opaque_untested(tri, tile);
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
        zless_edges(&mut self.zless, &edges);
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
