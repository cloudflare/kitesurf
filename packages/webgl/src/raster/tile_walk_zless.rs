// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl<'a> Raster<'a> {
    /// VRS-packed early-Z quad walk: each covered quad stages a 2x2 centre sample.
    #[inline(never)]
    pub(super) fn zless_span_vrs<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        self.zless_span_impl::<LEQUAL, COVERED, true>(tri, x0, y0, x1, y1);
    }

    /// Fine per-quad early-Z walk: each covered quad fills one batch slot through
    /// `queue_generic_quad`, keeping the interpolation loop out of this function.
    #[inline(never)]
    pub(super) fn zless_span_fine<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        self.zless_span_impl::<LEQUAL, COVERED, false>(tri, x0, y0, x1, y1);
    }

    /// The early-Z quad walk over one clipped tile box. `COVERED` skips the fill-rule compare
    /// when the caller proved every sample inside, leaving coverage to the bounds mask. The
    /// per-triangle constants stay in `ZlessTri` and the quad sample point is rebuilt from the
    /// scalar `qx`, so no vector stays live across a flush call or a loop stack check.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_span_impl<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        // The binner always appends `3 * vary_stride` interleaved varying values per triangle.
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        // A batch left by another triangle can only hold quads at other pixels, so its
        // front-facing mismatch can flush once here instead of once per quad below.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        // Horizontal 8x8 blocks touched by the clipped box, so a rejected block row can
        // skip all four quad rows of its 8-pixel band at once.
        let bx0 = ((x0 - tile.x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile.x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        // Sample points are half-integers, so `+ 0.5` here is exact and equals the previous
        // scanline's `+ 2.0` step bit for bit: no edge drift either way.
        let x_start = x0 & !1;
        // Quads wholly inside the clipped box need no per-lane bounds mask.
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile.y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        cache.hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let pair_y = (ly as u32) < (TILE_SIZE - 1) as u32;
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let lx = qx - tile.x;
                // A quad on a block boundary spans two bounds, so only skip whole quads.
                if skip_blocks != 0
                    && (lx & 7) != 7
                    && (ly & 7) != 7
                    && skip_blocks & (1 << hiz_block_local(lx, ly)) != 0
                {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        cache.hiz_skips += 1;
                    }
                    qx += 2;
                    continue;
                }
                let pair_ok = qx + 2 < x1 && pair_y && (lx as u32) <= (TILE_SIZE - 4) as u32;
                if pair_ok {
                    let lxb = lx + 2;
                    let skip_b = skip_blocks != 0
                        && (lxb & 7) != 7
                        && (ly & 7) != 7
                        && skip_blocks & (1 << hiz_block_local(lxb, ly)) != 0;
                    if !skip_b {
                        let interior = row_interior && qx >= x_int0 && qx + 2 < x_int1;
                        self.zless_quad_pair::<LEQUAL, COVERED, VRS>(tri, qx, qy, interior, src);
                        qx += 4;
                        continue;
                    }
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                self.zless_quad::<LEQUAL, COVERED, VRS>(tri, qx, qy, interior, src);
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
        self.tighten_hiz(tri);
    }

    /// Blocks whose stored `max_z` proves every sample behind them fails the depth test.
    #[inline(always)]
    pub(super) fn hiz_skip_mask<const LEQUAL: bool>(&self, tri: &PreparedTri) -> u16 {
        let Some(cache) = self.cache.as_ref() else {
            return 0;
        };
        if !cache.hiz_valid {
            return 0;
        }
        let mut min_z = tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias;
        if !min_z.is_finite() {
            return 0;
        }
        min_z = min_z.clamp(0.0, 1.0);
        let zl = Lane4::splat_f32(min_z);
        let mut mask = 0u16;
        for (i, block) in cache.hiz_max.as_chunks::<4>().0.iter().enumerate() {
            let max_z = Lane4::from_f32s(block[0], block[1], block[2], block[3]);
            let reject = if LEQUAL { zl.gt(max_z) } else { zl.ge(max_z) };
            mask |= ((reject.bitmask() & 0xF) as u16) << (i * 4);
        }
        mask
    }

    /// `hiz_skip_mask` monomorphized on the draw's depth func, for callers that are not
    /// themselves const-generic.
    #[inline(always)]
    pub(super) fn hiz_skip_mask_any(&self, tri: &PreparedTri) -> u16 {
        if self.lequal {
            self.hiz_skip_mask::<true>(tri)
        } else {
            self.hiz_skip_mask::<false>(tri)
        }
    }

    /// Folds this triangle's writes into the tile's running per-block coverage. A block whose
    /// pixels every triangle together overwrote is bounded by the highest depth any of them
    /// stored, so the running max stays a valid bound even after a later, nearer triangle.
    pub(super) fn tighten_hiz(&mut self, tri: &PreparedTri) {
        let blocks = core::mem::take(&mut self.hiz.tri_blocks);
        if !self.hiz_track || blocks == 0 {
            return;
        }
        let finite = tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite();
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        if !finite {
            // A non-finite depth is stored as 1.0, which can exceed any bound this draw
            // inherited, so the tile must never be persisted from this state.
            self.hiz.tainted = true;
            cache.hiz_valid = false;
            return;
        }
        if !cache.hiz_valid {
            return;
        }
        let max_z = (tri.z[0].max(tri.z[1]).max(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
        let mut m = blocks;
        while m != 0 {
            let b = (m.trailing_zeros() as usize) & 15;
            m &= m - 1;
            if max_z > self.hiz.written_z[b] {
                self.hiz.written_z[b] = max_z;
            }
            if self.hiz.written[b] == u64::MAX {
                cache.hiz_max[b] = cache.hiz_max[b].min(self.hiz.written_z[b]);
            }
        }
    }

    /// One quad of the early-Z walk: coverage from the fill rules (or the caller's proof),
    /// the clipped-box mask, the pending-quad flush, then `w`, `z`, the early-Z compare and
    /// the queue. The sample point is rebuilt after the flush so no vector spans the call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_quad<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        interior: bool,
        src: &[f32],
    ) {
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        if COVERED {
            let mut cov_bits = 0xF;
            if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
                if qx < bx0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_bits &= !0b1010;
                }
                if qy < by0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov_bits &= !0b1100;
                }
            }
            if cov_bits == 0 {
                return;
            }
            // Coverage needs no edge values, so the same-pixel flush runs before any vector.
            if self.batch.multi_tri && self.pending_has_quad(qx, qy) {
                self.finish_staged_vrs(tri);
                self.flush();
            }
            let xs = quad_xs(qx, &self.zless);
            let inv_area = self.zless.inv_area;
            let w2 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]).mul(inv_area);
            let w1 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]).mul(inv_area);
            let cur = self.load_depth_quad(qx, qy);
            self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
            return;
        }
        let xs = quad_xs(qx, &self.zless);
        let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_bits = e0
            .ge(self.zless.eth[0])
            .and(e1.ge(self.zless.eth[1]))
            .and(e2.ge(self.zless.eth[2]))
            .bitmask();
        if cov_bits == 0 {
            return;
        }
        if !interior && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qx < bx0 {
                cov_bits &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_bits &= !0b1010;
            }
            if qy < by0 {
                cov_bits &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_bits &= !0b1100;
            }
            if cov_bits == 0 {
                return;
            }
        }
        if self.batch.multi_tri && self.pending_has_quad(qx, qy) {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let inv_area = self.zless.inv_area;
        let w2 = e0.mul(inv_area);
        let w1 = e2.mul(inv_area);
        let cur = self.load_depth_quad(qx, qy);
        self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
    }

    /// Queues one covered quad whose depth quad `cur` is already loaded.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_queue_quad<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1: Lane4,
        w2: Lane4,
        cov_bits: u32,
        cur: Lane4,
        src: &[f32],
    ) {
        let z = interp_depth_lane(&self.zless.zc, w1, w2, self.zless.bias);
        let zl = z.max(self.zless.zero).min(self.zless.one);
        let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
        let ok_bits = cov_bits & pass.bitmask();
        if ok_bits == 0 {
            return;
        }
        if VRS {
            self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        } else {
            self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        }
    }

    /// Queues two adjacent early-Z quads, sharing the per-triangle depth constants.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_queue_pair<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1a: Lane4,
        w2a: Lane4,
        cov_a: u32,
        cur_a: Lane4,
        w1b: Lane4,
        w2b: Lane4,
        cov_b: u32,
        cur_b: Lane4,
        src: &[f32],
    ) {
        let zc = self.zless.zc;
        let bias = self.zless.bias;
        let zero = self.zless.zero;
        let one = self.zless.one;
        let za = zc[0].add(w1a.mul(zc[1])).add(w2a.mul(zc[2]));
        let zb = zc[0].add(w1b.mul(zc[1])).add(w2b.mul(zc[2]));
        let (za, zb) = if bias != 0.0 {
            let b = Lane4::splat_f32(bias);
            (za.add(b), zb.add(b))
        } else {
            (za, zb)
        };
        let zla = za.max(zero).min(one);
        let zlb = zb.max(zero).min(one);
        let ok_a = cov_a & if LEQUAL { zla.le(cur_a) } else { zla.lt(cur_a) }.bitmask();
        let ok_b = cov_b & if LEQUAL { zlb.le(cur_b) } else { zlb.lt(cur_b) }.bitmask();
        if ok_a != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            } else {
                self.queue_fine_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            }
        }
        if ok_b != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            } else {
                self.queue_fine_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            }
        }
    }

    /// Two horizontally adjacent early-Z quads sharing one pair of contiguous row loads.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_quad_pair<const LEQUAL: bool, const COVERED: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        interior: bool,
        src: &[f32],
    ) {
        let qxb = qx + 2;
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        if COVERED {
            if interior {
                if self.batch.multi_tri
                    && (self.pending_has_quad(qx, qy) || self.pending_has_quad(qxb, qy))
                {
                    self.finish_staged_vrs(tri);
                    self.flush();
                }
                let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
                    Some(pair) => pair,
                    None => self.load_depth_pair_fallback(qx, qy),
                };
                let xs_a = quad_xs(qx, &self.zless);
                let xs_b = xs_a.add(self.zless.two);
                let inv_area = self.zless.inv_area;
                let ea0 = self.zless.ea[0];
                let ey0 = self.zless.ey[0];
                let ea2 = self.zless.ea[2];
                let ey2 = self.zless.ey[2];
                let w2a = xs_a.mul(ea0).add(ey0).mul(inv_area);
                let w1a = xs_a.mul(ea2).add(ey2).mul(inv_area);
                let w2b = xs_b.mul(ea0).add(ey0).mul(inv_area);
                let w1b = xs_b.mul(ea2).add(ey2).mul(inv_area);
                self.zless_queue_pair::<LEQUAL, VRS>(
                    tri, qx, qy, w1a, w2a, 0xF, cur_a, w1b, w2b, 0xF, cur_b, src,
                );
                return;
            }
            self.zless_pair_covered_bounds::<LEQUAL, VRS>(tri, qx, qy, src);
            return;
        }
        let xs_a = quad_xs(qx, &self.zless);
        let xs_b = xs_a.add(self.zless.two);
        let e0a = xs_a.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1a = xs_a.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2a = xs_a.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_a = e0a
            .ge(self.zless.eth[0])
            .and(e1a.ge(self.zless.eth[1]))
            .and(e2a.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_a != 0 && (qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qx < bx0 {
                cov_a &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_a &= !0b1010;
            }
            if qy < by0 {
                cov_a &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_a &= !0b1100;
            }
        }
        let e0b = xs_b.mul(self.zless.ea[0]).add(self.zless.ey[0]);
        let e1b = xs_b.mul(self.zless.ea[1]).add(self.zless.ey[1]);
        let e2b = xs_b.mul(self.zless.ea[2]).add(self.zless.ey[2]);
        let mut cov_b = e0b
            .ge(self.zless.eth[0])
            .and(e1b.ge(self.zless.eth[1]))
            .and(e2b.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_b != 0 && (qxb < bx0 || qxb + 1 >= bx1 || qy < by0 || qy + 1 >= by1) {
            if qxb < bx0 {
                cov_b &= !0b0101;
            }
            if qxb + 1 >= bx1 {
                cov_b &= !0b1010;
            }
            if qy < by0 {
                cov_b &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_b &= !0b1100;
            }
        }
        if cov_a == 0 && cov_b == 0 {
            return;
        }
        if self.batch.multi_tri
            && ((cov_a != 0 && self.pending_has_quad(qx, qy))
                || (cov_b != 0 && self.pending_has_quad(qxb, qy)))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
            Some(pair) => pair,
            None => self.load_depth_pair_fallback(qx, qy),
        };
        let inv_area = self.zless.inv_area;
        let w2a = e0a.mul(inv_area);
        let w1a = e2a.mul(inv_area);
        let w2b = e0b.mul(inv_area);
        let w1b = e2b.mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }

    /// Covered pair on a triangle bounds edge: coverage is the bounds mask alone, and the
    /// boundary path stays out of the interior pair loop's hot code.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_pair_covered_bounds<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        src: &[f32],
    ) {
        let qxb = qx + 2;
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let mut cov_a = 0xF;
        let mut cov_b = 0xF;
        if qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
            if qx < bx0 {
                cov_a &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov_a &= !0b1010;
            }
            if qy < by0 {
                cov_a &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_a &= !0b1100;
            }
        }
        if qxb < bx0 || qxb + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
            if qxb < bx0 {
                cov_b &= !0b0101;
            }
            if qxb + 1 >= bx1 {
                cov_b &= !0b1010;
            }
            if qy < by0 {
                cov_b &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov_b &= !0b1100;
            }
        }
        if cov_a == 0 && cov_b == 0 {
            return;
        }
        // Coverage needs no edge values, so the same-pixel flush runs before any vector.
        if self.batch.multi_tri
            && ((cov_a != 0 && self.pending_has_quad(qx, qy))
                || (cov_b != 0 && self.pending_has_quad(qxb, qy)))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let (cur_a, cur_b) = match self.load_depth_pair(qx, qy) {
            Some(pair) => pair,
            None => self.load_depth_pair_fallback(qx, qy),
        };
        let xs_a = quad_xs(qx, &self.zless);
        let xs_b = xs_a.add(self.zless.two);
        let inv_area = self.zless.inv_area;
        let ea0 = self.zless.ea[0];
        let ey0 = self.zless.ey[0];
        let ea2 = self.zless.ea[2];
        let ey2 = self.zless.ey[2];
        let w2a = xs_a.mul(ea0).add(ey0).mul(inv_area);
        let w1a = xs_a.mul(ea2).add(ey2).mul(inv_area);
        let w2b = xs_b.mul(ea0).add(ey0).mul(inv_area);
        let w1b = xs_b.mul(ea2).add(ey2).mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }
}
