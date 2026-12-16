// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl<'a> Raster<'a> {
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
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        // The full-tile strip writes batch slots directly, so it cannot carry VRS quads.
        if !self.vrs {
            let covers_tile = tri_covers_tile(tri, tile, ctx.clip, width, height);
            let affine = tri.inv_w[0].is_finite()
                && tri.inv_w[0] >= f32::MIN_POSITIVE
                && tri_const_inv_inv_w(tri.inv_w).is_some();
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
        if vrs {
            // VRS staging stays call-free inside the x-loop; finished groups and the full
            // batch flush once per chunk so TurboFan keeps the edge vectors in registers.
            let mut c_buf = [0u64; VRS_QUADS];
            let flush_write_depth = self.flush_write_depth;
            debug_assert_eq!(
                self.batch.quads, 0,
                "a VRS batch must not hold per-quad slots"
            );
            while rows != 0 {
                let ys = quad_ys(qy, &self.zless);
                let ey = [
                    self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                    self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                    self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
                ];
                let qy_hi = u64::from(qy as u32) << 32;
                let mut qx = x_start;
                while qx < x1 {
                    let chunk_start = self.batch.vrs_quads;
                    let mut q = chunk_start;
                    let mut acc = 0u32;
                    {
                        let batch = &mut *self.batch;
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
                                    let w1 = e2.mul(inv_area);
                                    let w2 = e0.mul(inv_area);
                                    let z = if needs_z {
                                        interp_depth_lane(&zc, w1, w2, bias)
                                    } else {
                                        zero
                                    };
                                    let w1s = w1.to_f32s();
                                    let w2s = w2.to_f32s();
                                    let (c1v, c2v) = if cov_bits == 0xF {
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
                                    let slot = q & (VRS_QUADS - 1);
                                    c_buf[slot] =
                                        u64::from(c1v.to_bits()) | (u64::from(c2v.to_bits()) << 32);
                                    batch.vrs_pos[slot] = u64::from(qx as u32) | qy_hi;
                                    batch.vrs_mask[slot] =
                                        cov_bits as u16 | ((cov_bits as u16) << 8);
                                    acc |= (1 << slot) | (cov_bits << 16);
                                    if flush_write_depth {
                                        batch.vrs_depth[slot] = z;
                                    }
                                    q += 1;
                                    #[cfg(test)]
                                    {
                                        self.vrs_quads_pushed += 1;
                                    }
                                    if q == VRS_QUADS {
                                        break;
                                    }
                                }
                            }
                            qx += 2;
                            if qx >= x1 {
                                break;
                            }
                        }
                    }
                    let tile_y = self.tile.y;
                    let r0 = (qy - tile_y) as u32;
                    let r1 = r0.wrapping_add(1);
                    let row_b0 = u32::from(r0 < TILE_SIZE as u32) << (r0 & 31);
                    let row_b1 = u32::from(r1 < TILE_SIZE as u32) << (r1 & 31);
                    let touch = acc >> 16;
                    let m0 = 0u32.wrapping_sub(u32::from(touch & 0b0011 != 0));
                    let m1 = 0u32.wrapping_sub(u32::from(touch & 0b1100 != 0));
                    let chunk_rows = (row_b0 & m0) | (row_b1 & m1);
                    self.finish_vrs_chunk(
                        tri,
                        src,
                        chunk_start,
                        q,
                        &c_buf,
                        acc & 0xFFFF,
                        chunk_rows,
                    );
                    if q == VRS_QUADS {
                        qx += 2;
                    }
                }
                qy += 2;
                rows -= 1;
            }
        } else {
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
        }
        self.finish_staged_vrs(tri);
    }

    /// Finishes the staged VRS lanes in `[start, end)` and flushes a full 16-quad batch.
    /// Keeps the per-group `finish_vrs_stage` and `flush` calls out of the quad loop.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn finish_vrs_chunk(
        &mut self,
        tri: &PreparedTri,
        src: &[f32],
        start: usize,
        end: usize,
        c_buf: &[u64; VRS_QUADS],
        chunk_cov: u32,
        chunk_rows: u32,
    ) {
        self.batch.vrs_quads = end;
        if start == 0 && end > 0 {
            self.batch.front = tri.front_facing;
        }
        self.batch.cov |= chunk_cov;
        self.batch.vrs_rows |= chunk_rows;
        let mut s = start;
        while s < end {
            let lo = s & 3;
            let len = (4 - lo).min(end - s);
            let mut j = 0;
            while j < len {
                let idx = (s + j) & (VRS_QUADS - 1);
                let lane = idx & 3;
                let bits = c_buf[idx];
                self.batch.vrs_stage_c1[lane] = f32::from_bits(bits as u32);
                self.batch.vrs_stage_c2[lane] = f32::from_bits((bits >> 32) as u32);
                j += 1;
            }
            self.batch.vrs_stage_start = s;
            self.batch.vrs_stage_len = len;
            self.finish_vrs_stage(tri, src);
            s += len;
        }
        if end == VRS_QUADS {
            self.flush();
        }
    }

    /// Covered affine fast path for `tile_tri_opaque_untested`: the caller proved every
    /// sample in the clipped box passes every fill rule and `inv_w` is constant, so the
    /// varying value is a plane in the quad sample coordinates. Each strip adds one
    /// per-varying row term and one precomputed column term.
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
        // This path fills whole strips from slot 0, so any queued batch lands first.
        if self.pending_len() > 0 || self.batch.multi_tri {
            self.flush();
        }
        self.batch.front = tri.front_facing;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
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
        let pw_scale = if !need_inv_w {
            0.0
        } else if skip_w_scale {
            1.0
        } else {
            1.0 / tri.inv_w[0]
        };
        // e0 depends only on x and e2 only on y when those edge terms vanish; then the
        // generic two-step varying form collapses to one row term and one column term.
        let exact_axis = !simple && edges[0].b == 0.0 && edges[2].a == 0.0;
        if exact_axis {
            let Batch {
                affine_base,
                affine_dx,
                affine_dy,
                ..
            } = &mut *self.batch;
            for (i, v) in src.chunks_exact(3).take(stride).enumerate() {
                let [a, d1, d2] = v else { continue };
                affine_base[i] = *a;
                affine_dy[i] = *d1;
                affine_dx[i] = *d2;
            }
        } else if stride != 0 {
            let scale = tri.inv_area * pw_scale;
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
        if exact_axis || stride != 0 {
            let n_cols = (((x1 - x_start) + 1) / 2).clamp(0, AFFINE_COLS as i32) as usize;
            if exact_axis {
                let ys_first = quad_ys(y0 & !1, &self.zless);
                let ey0_lane = self.zless.eb[0].mul(ys_first).add(self.zless.ec[0]);
                let ea0 = self.zless.ea[0];
                let inv_area = self.zless.inv_area;
                for k in 0..n_cols {
                    let qx = x_start + 2 * k as i32;
                    let xs = quad_xs(qx, &self.zless);
                    let e0 = xs.mul(ea0).add(ey0_lane);
                    let w2 = e0.mul(inv_area);
                    let pw2 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w2
                    } else {
                        w2.mul(inv_inv_w_lane)
                    };
                    self.batch.affine_col_w2[k] = w2;
                    self.batch.affine_col_pw2[k] = pw2;
                }
            } else {
                for k in 0..n_cols {
                    let qx = x_start + 2 * k as i32;
                    self.batch.affine_col_pw2[k] = quad_xs(qx, &self.zless);
                }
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
            let mut exact_z_row = zero;
            if row_interior {
                if exact_axis {
                    let e2 = self.zless.ey[2].add(zero);
                    let inv_area = self.zless.inv_area;
                    let w1 = e2.mul(inv_area);
                    let pw1 = if !need_inv_w {
                        zero
                    } else if skip_w_scale {
                        w1
                    } else {
                        w1.mul(inv_inv_w_lane)
                    };
                    let zc = self.zless.zc;
                    if needs_z {
                        exact_z_row = zc[0].add(w1.mul(zc[1]));
                    }
                    if stride != 0 {
                        let Batch {
                            affine_row,
                            affine_base,
                            affine_dy,
                            ..
                        } = &mut *self.batch;
                        for i in 0..stride {
                            affine_row[i] = Lane4::splat_f32(affine_base[i])
                                .add(Lane4::splat_f32(affine_dy[i]).mul(pw1));
                        }
                    }
                } else if stride != 0 {
                    let y_top = qy as f32 + 0.5;
                    let y_bot = qy as f32 + 1.5;
                    let Batch {
                        affine_row,
                        affine_base,
                        affine_dy,
                        ..
                    } = &mut *self.batch;
                    for i in 0..stride {
                        let base = affine_base[i];
                        let dy = affine_dy[i];
                        let top = base + dy * y_top;
                        let bot = base + dy * y_bot;
                        affine_row[i] = Lane4::from_f32s(top, top, bot, bot);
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
                while qx + 6 < x_int1 {
                    if self.batch.quads > 0 {
                        self.flush();
                    }
                    {
                        let col0 = ((qx - x_start) >> 1) as usize;
                        let mut xs_arr = [zero; QUADS_PER_BATCH];
                        if need_xy_builtin {
                            for (ql, xs) in xs_arr.iter_mut().enumerate() {
                                *xs = quad_xs(qx + (ql as i32) * 2, &self.zless);
                            }
                        }
                        let inv_w_lane = self.zless.inv_w;
                        let zc2 = self.zless.zc[2];
                        let bias = self.zless.bias;
                        {
                            let Batch {
                                qx: bqx,
                                qy: bqy,
                                depth,
                                inv_w,
                                frag_x,
                                frag_y: bfy,
                                affine_col_w2,
                                affine_col_pw2,
                                affine_row,
                                affine_dx,
                                fs_in,
                                ..
                            } = &mut *self.batch;
                            for ql in 0..QUADS_PER_BATCH {
                                let slot_qx = qx + (ql as i32) * 2;
                                bqx[ql] = slot_qx;
                                bqy[ql] = qy;
                                if needs_z {
                                    let z = exact_z_row.add(affine_col_w2[col0 + ql].mul(zc2));
                                    depth[ql] = if bias != 0.0 {
                                        z.add(Lane4::splat_f32(bias))
                                    } else {
                                        z
                                    };
                                } else {
                                    depth[ql] = zero;
                                }
                                if need_w_builtin {
                                    inv_w[ql] = inv_w_lane;
                                }
                                if need_xy_builtin {
                                    frag_x[ql] = xs_arr[ql];
                                    bfy[ql] = frag_y;
                                }
                            }
                            if stride != 0 {
                                for i in 0..stride {
                                    let d = Lane4::splat_f32(affine_dx[i]);
                                    let row = affine_row[i];
                                    let Some(out) = fs_in.get_mut(i) else {
                                        continue;
                                    };
                                    for ql in 0..QUADS_PER_BATCH {
                                        out.0[ql] = row.add(d.mul(affine_col_pw2[col0 + ql]));
                                    }
                                }
                            }
                        }
                        #[cfg(test)]
                        if !exact_axis {
                            self.direct_affine_quads += QUADS_PER_BATCH;
                        }
                    }
                    self.batch.cov = 0xFFFF;
                    self.batch.early_ok = 0xFFFF;
                    self.batch.rows |= quad_row_mask(qy, tile.y, 0xF);
                    self.batch.quads = QUADS_PER_BATCH;
                    self.flush();
                    qx += 2 * QUADS_PER_BATCH as i32;
                }
                while qx < x1 {
                    let cov = if qx >= x_int0 && qx < x_int1 {
                        0xF
                    } else {
                        quad_cov_bounds(qx, qy, x0, y0, x1, y1)
                    };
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
        if self.batch.quads > 0 {
            self.flush();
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
    use crate::target::DepthState;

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
}
