// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl<'a> Raster<'a> {
    /// Fast path 1: depth-free solid fill or stencil-only mask, no VM or blend.
    #[inline(never)]
    pub(super) fn tile_tri_solid_or_stencil(&mut self, tri: &PreparedTri, tile: Rect) {
        let ctx = self.ctx;
        if self.cache.is_none() {
            return;
        }
        #[cfg(test)]
        {
            self.solid_path_tiles += 1;
        }
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
        let packed = ctx.fast_packed;
        let write_color = ctx.writes_color;
        // Pure opaque solid fill of a provably interior box: fill whole rows directly.
        if let Some(px) = packed {
            if !stencil_on
                && !ctx.needs_depth
                && ctx.state.color_mask == [true; 4]
                && write_color
                && box_interior(tri, x0, y0, x1, y1)
            {
                let lx0 = (x0 - tile.x) as usize;
                let lx1 = (x1 - tile.x) as usize;
                let ly0 = (y0 - tile.y) as usize;
                let ly1 = (y1 - tile.y) as usize;
                let tw = (self.target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
                let rows = row_range_mask(ly0, ly1);
                let full_width = lx0 == 0 && lx1 == tw;
                if !full_width {
                    self.ensure_color_rows(rows);
                }
                let Some(cache) = self.cache.as_mut() else {
                    return;
                };
                if lx0 == 0 && lx1 == TILE_STRIDE && ly0 == 0 && ly1 == TILE_SIZE as usize {
                    cache.color.fill(px);
                } else {
                    for y in y0..y1 {
                        let row = (y - tile.y) as usize;
                        let dst = row * TILE_STRIDE;
                        if let Some(span) = cache.color.get_mut(dst + lx0..dst + lx1) {
                            span.fill(px);
                        }
                    }
                }
                cache.dirty_color |= rows;
                if full_width {
                    cache.loaded_color |= rows;
                }
                return;
            }
        }
        if write_color {
            let ly0 = (y0 - tile.y) as usize;
            let ly1 = (y1 - tile.y) as usize;
            self.ensure_color_rows(row_range_mask(ly0, ly1));
        }
        if stencil_on {
            // Stencil traffic is rare, so the tested walk lives in its own cold frame and
            // the common fill loop below keeps no call site.
            self.tile_tri_solid_stencil(tri, tile, x0, y0, x1, y1);
            return;
        }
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
        self.zless.eth = edge_thresholds(&edges);
        if !write_color {
            return;
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let front = tri.front_facing;
        // Sample points are half-integers, so adding 2.0 to them is exact: no edge drift.
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            let mut xs = quad_xs(qx, &self.zless);
            while qx < x1 {
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let c0v = e0.ge(self.zless.eth[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let c1v = e1.ge(self.zless.eth[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let cov = c0v.and(c1v).and(e2.ge(self.zless.eth[2]));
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
                    // A fully covered quad with no stencil is four identical packed stores.
                    if cov_bits == 0xF {
                        if let Some(packed) = packed {
                            let idx = ((qy - tile.y) as usize * TILE_STRIDE
                                + (qx - tile.x) as usize)
                                & TILE_MASK;
                            cache.color[idx] = packed;
                            cache.color[(idx + 1) & TILE_MASK] = packed;
                            cache.color[(idx + TILE_STRIDE) & TILE_MASK] = packed;
                            cache.color[(idx + TILE_STRIDE + 1) & TILE_MASK] = packed;
                            cache.mark_color_quad(idx);
                        }
                    } else {
                        solid_or_stencil_quad_slow(
                            cache,
                            ctx.state,
                            front,
                            qx,
                            qy,
                            tile,
                            cov_bits,
                            packed,
                            write_color,
                            false,
                            &mut self.zless,
                        );
                        // Rebuild the quad sample point so no vector stays live across the call.
                        xs = quad_xs(qx + 2, &self.zless);
                        qx += 2;
                        continue;
                    }
                }
                xs = xs.add(Lane4::splat_f32(2.0));
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Stencil-tested solid walk, outlined so the common fill loop above stays a leaf.
    #[cold]
    #[inline(never)]
    pub(super) fn tile_tri_solid_stencil(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let ctx = self.ctx;
        let packed = ctx.fast_packed;
        let write_color = ctx.writes_color;
        let front = tri.front_facing;
        let face = *stencil_face(ctx.state, front);
        let fast_replace = !write_color
            && face.func == CompareFunc::Always
            && face.zpass == StencilOp::Replace
            && face.write_mask == 0xFF;
        if fast_replace && box_interior(tri, x0, y0, x1, y1) {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            let lx0 = (x0 - tile.x) as usize;
            let lx1 = (x1 - tile.x) as usize;
            let ly0 = (y0 - tile.y) as usize;
            let ly1 = (y1 - tile.y) as usize;
            if lx0 == 0 && lx1 == TILE_STRIDE {
                let start = ly0 * TILE_STRIDE;
                let end = ly1 * TILE_STRIDE;
                if let Some(span) = cache.stencil.get_mut(start..end) {
                    span.fill(face.ref_val);
                }
            } else {
                for y in y0..y1 {
                    let row = (y - tile.y) as usize;
                    let base = row * TILE_STRIDE;
                    if let Some(span) = cache.stencil.get_mut(base + lx0..base + lx1) {
                        span.fill(face.ref_val);
                    }
                }
            }
            cache.dirty_stencil |= row_range_mask(ly0, ly1);
            return;
        }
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
        self.zless.eth = edge_thresholds(&edges);
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let x_start = x0 & !1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let mut qx = x_start;
            let mut xs = quad_xs(qx, &self.zless);
            while qx < x1 {
                let e0 = xs.mul(self.zless.ea[0]).add(self.zless.ey[0]);
                let c0v = e0.ge(self.zless.eth[0]);
                let e1 = xs.mul(self.zless.ea[1]).add(self.zless.ey[1]);
                let c1v = e1.ge(self.zless.eth[1]);
                let e2 = xs.mul(self.zless.ea[2]).add(self.zless.ey[2]);
                let cov = c0v.and(c1v).and(e2.ge(self.zless.eth[2]));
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
                        if fast_replace {
                            if cov_bits == 0xF {
                                let idx = ((qy - tile.y) as usize * TILE_STRIDE
                                    + (qx - tile.x) as usize)
                                    & TILE_MASK;
                                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                                cache.stencil[idx] = face.ref_val;
                                cache.stencil[(idx + 1) & TILE_MASK] = face.ref_val;
                                cache.stencil[at2] = face.ref_val;
                                cache.stencil[(at2 + 1) & TILE_MASK] = face.ref_val;
                                cache.dirty_stencil |= row_mask(idx) | row_mask(at2);
                            } else {
                                let mut m = cov_bits;
                                while m != 0 {
                                    let i = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let px = qx + (i as i32 & 1);
                                    let py = qy + (i as i32 >> 1);
                                    let idx = ((py - tile.y) as usize * TILE_STRIDE
                                        + (px - tile.x) as usize)
                                        & TILE_MASK;
                                    cache.stencil[idx] = face.ref_val;
                                    cache.dirty_stencil |= row_mask(idx);
                                }
                            }
                            xs = xs.add(Lane4::splat_f32(2.0));
                            qx += 2;
                            continue;
                        }
                        solid_or_stencil_quad_slow(
                            cache,
                            ctx.state,
                            front,
                            qx,
                            qy,
                            tile,
                            cov_bits,
                            packed,
                            write_color,
                            true,
                            &mut self.zless,
                        );
                        // Rebuild the quad sample point so no vector stays live across the call.
                        xs = quad_xs(qx + 2, &self.zless);
                        qx += 2;
                        continue;
                    }
                }
                xs = xs.add(Lane4::splat_f32(2.0));
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Fast path 2: SIMD early-Z for an opaque depth-tested shader, then batch shading.
    /// Cutout draws share the loop; only `flush` re-tests depth. `LEQUAL` is a const so
    /// `LESS` keeps its strict compare with no per-quad branch.
    #[inline(never)]
    pub(super) fn tile_tri_opaque_zless<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
    ) {
        self.begin_tri();
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // A box whose four corner samples all pass every fill rule needs no per-quad
        // edge compare; the tight loop below then writes coverage from the bounds mask.
        let interior = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        if self.opaque_const
            && ZLESS_CONST[usize::from(self.lequal)](self, tri, x0, y0, x1, y1, interior)
        {
            return;
        }
        let code =
            (usize::from(LEQUAL) << 2) | (usize::from(self.vrs) << 1) | usize::from(interior);
        ZLESS_SPANS[code](self, tri, x0, y0, x1, y1);
    }

    /// Constant-color opaque triangle: interior fill, span fill, or the regular early-Z walk.
    /// Outlined so the common non-constant draw keeps a small hot function.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_tri_opaque_const<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        interior: bool,
    ) -> bool {
        self.tile_tri_opaque_const_impl(tri, x0, y0, x1, y1, interior, LEQUAL)
    }

    /// Runtime depth-func body of `tile_tri_opaque_const`, shared by both `LEQUAL` wrappers.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn tile_tri_opaque_const_impl(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        interior: bool,
        lequal: bool,
    ) -> bool {
        let Some(px) = self.const_color_px(tri) else {
            return false;
        };
        if !tri.inv_area.is_finite() {
            return false;
        }
        let skip_blocks = self.hiz_skip_mask(tri, lequal);
        if self.pending_len() > 0 {
            self.flush();
        }
        let const_z = if tri.z[0] == tri.z[1] && tri.z[1] == tri.z[2] && tri.z[0].is_finite() {
            let zr = tri.z[0] + tri.depth_bias;
            zr.is_finite().then_some(zr.clamp(0.0, 1.0))
        } else {
            None
        };
        if interior && const_z.is_some() && skip_blocks == 0 {
            let z = const_z.unwrap_or(0.0);
            self.tile_const_z_interior(tri, x0, y0, x1, y1, px, z.to_bits(), lequal);
            return true;
        }
        let const_zraw = if tri.z[0] == tri.z[1] && tri.z[1] == tri.z[2] && tri.z[0].is_finite() {
            Some(tri.z[0] + tri.depth_bias)
        } else {
            None
        };
        if const_span_safe(tri) {
            match const_zraw {
                Some(_) => {
                    self.tile_const_color_span::<true>(tri, x0, y0, x1, y1, px, skip_blocks, lequal)
                }
                None => self.tile_const_color_span::<false>(
                    tri,
                    x0,
                    y0,
                    x1,
                    y1,
                    px,
                    skip_blocks,
                    lequal,
                ),
            }
            return true;
        }
        false
    }

    /// Packs a triangle's constant opaque color, or `None` when the kernel or varyings vary.
    #[inline(always)]
    pub(super) fn const_color_px(&self, tri: &PreparedTri) -> Option<[u8; 4]> {
        let ctx = self.ctx;
        if matches!(
            ctx.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        ) {
            return ctx.fast_packed;
        }
        let NativeFragKernel::VaryingColor {
            slot,
            has_alpha,
            alpha_const,
        } = *self.native_kernel?
        else {
            return None;
        };
        if !tri
            .inv_w
            .iter()
            .all(|&w| w.is_finite() && w > 0.0 && (1.0 / w).is_finite())
        {
            return None;
        }
        let stride = ctx.vary_stride;
        let s = slot as usize;
        let need = if has_alpha { 4 } else { 3 };
        if s.checked_add(need)? > stride {
            return None;
        }
        let base = tri.vary_base;
        let len = stride.checked_mul(3)?;
        let src = self.vary.get(base..base.checked_add(len)?)?;
        let mut c = [0.0f32; 4];
        for (i, slot) in c.iter_mut().enumerate().take(need) {
            let at = 3 * (s + i);
            let v0 = *src.get(at)?;
            let d1 = *src.get(at + 1)?;
            let d2 = *src.get(at + 2)?;
            if d1 != 0.0 || d2 != 0.0 {
                return None;
            }
            *slot = v0;
        }
        if !has_alpha {
            c[3] = alpha_const;
        }
        let mut px = pack_u8x4(c);
        if ctx.force_opaque_alpha {
            px[3] = 255;
        }
        Some(px)
    }

    /// Interior constant-depth constant-color fill: direct rows or 4-wide depth compare.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_const_z_interior(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        z_bits: u32,
        lequal: bool,
    ) {
        let z = f32::from_bits(z_bits);
        let tile = *self.tile;
        let lx0 = (x0 - tile.x) as usize;
        let lx1 = (x1 - tile.x) as usize;
        let ly0 = (y0 - tile.y) as usize;
        let ly1 = (y1 - tile.y) as usize;
        let rows = row_range_mask(ly0, ly1);
        let tw = (self.target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
        let full_width = lx0 == 0 && lx1 == tw;
        let clean = self
            .cache
            .as_ref()
            .is_some_and(|cache| cache.depth_clean && cache.dirty_depth == 0);
        let clear = self.target.clear_depth_val();
        let passes_clear = if lequal { z <= clear } else { z < clear };
        if !(clean && passes_clear) {
            self.tile_const_z_interior_depth(tri, x0, y0, x1, y1, px, z_bits, lequal);
            return;
        }
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            if !full_width {
                let missing = rows & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
            }
            if full_width && tw == TILE_STRIDE {
                let start = ly0 * TILE_STRIDE;
                let end = ly1 * TILE_STRIDE;
                if let Some(span) = cache.color.get_mut(start..end) {
                    span.fill(px);
                }
                if let Some(span) = cache.depth.get_mut(start..end) {
                    span.fill(z);
                }
            } else {
                for y in y0..y1 {
                    let row = (y - tile.y) as usize;
                    fill_color_depth_span(cache, row * TILE_STRIDE, lx0, lx1, px, z);
                }
            }
            dirty_c |= rows;
            dirty_d |= rows;
            if full_width {
                cache.loaded_color |= rows;
            }
            Self::note_hiz_rect(hiz_written, hiz_blocks, tile, x0, y0, x1, y1);
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }

    /// Depth-tested constant-depth interior fill, outlined so the clean path stays small.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_const_z_interior_depth(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        z_bits: u32,
        lequal: bool,
    ) {
        let z = f32::from_bits(z_bits);
        let tile = *self.tile;
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            for y in y0..y1 {
                let row = (y - tile.y) as usize;
                let row_bit = 1u32 << (row as u32 & 31);
                let mut row_pass = 0u32;
                let mut x = x0;
                let zl = Lane4::splat_f32(z);
                while x + 4 <= x1 {
                    let col = (x - tile.x) as usize;
                    let idx = (row * TILE_STRIDE + col) & TILE_MASK;
                    let cur = Lane4::from_f32s(
                        cache.depth[idx],
                        cache.depth[(idx + 1) & TILE_MASK],
                        cache.depth[(idx + 2) & TILE_MASK],
                        cache.depth[(idx + 3) & TILE_MASK],
                    );
                    let pass = if lequal { zl.le(cur) } else { zl.lt(cur) };
                    row_pass |= (pass.bitmask() & 0xF) << (col as u32);
                    x += 4;
                }
                while x < x1 {
                    let col = (x - tile.x) as usize;
                    let idx = (row * TILE_STRIDE + col) & TILE_MASK;
                    let pass = if lequal {
                        z <= cache.depth[idx]
                    } else {
                        z < cache.depth[idx]
                    };
                    if pass {
                        row_pass |= 1u32 << (col as u32);
                    }
                    x += 1;
                }
                if row_pass == 0 {
                    continue;
                }
                if cache.loaded_color & row_bit == 0 {
                    let missing = row_bit & !cache.loaded_color;
                    if missing != 0 {
                        let n = load_color_rows(cache, target, tile, missing);
                        #[cfg(test)]
                        {
                            loaded += n;
                        }
                        #[cfg(not(test))]
                        let _ = n;
                    }
                }
                let mut m = row_pass;
                while m != 0 {
                    let lx = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let at = (row * TILE_STRIDE + lx) & TILE_MASK;
                    cache.color[at] = px;
                    cache.depth[at] = z;
                    let b = (((row >> 3) << 2) | (lx >> 3)) & 15;
                    let bit = (((row & 7) * 8 + (lx & 7)) as u32) & 63;
                    hiz_written[b] |= 1u64 << bit;
                    *hiz_blocks |= 1u16 << (b & 15);
                }
                dirty_c |= row_bit;
                dirty_d |= row_bit;
            }
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }

    /// Constant-color early-Z span with direct cache writes and no batch staging.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tile_const_color_span<const CONST_Z: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        px: [u8; 4],
        skip_blocks: u16,
        lequal: bool,
    ) {
        let tile = *self.tile;
        let clean_skip = CONST_Z && {
            let clean = self
                .cache
                .as_ref()
                .is_some_and(|cache| cache.depth_clean && cache.dirty_depth == 0);
            let clear = self.target.clear_depth_val();
            let zraw = tri.z[0] + tri.depth_bias;
            if !zraw.is_finite() || !clean {
                false
            } else {
                let zl = zraw.clamp(0.0, 1.0);
                if lequal {
                    zl <= clear
                } else {
                    zl < clear
                }
            }
        };
        #[cfg(test)]
        let mut loaded = 0usize;
        {
            let Raster {
                cache, target, hiz, ..
            } = self;
            let Some(cache) = cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut hiz.written;
            let hiz_blocks = &mut hiz.tri_blocks;
            let mut dirty_c = cache.dirty_color;
            let mut dirty_d = cache.dirty_depth;
            if clean_skip {
                let rows = row_range_mask((y0 - tile.y) as usize, (y1 - tile.y) as usize);
                let missing = rows & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
            }
            for py in y0..y1 {
                let ly = py - tile.y;
                let row_bit = 1u32 << (ly as u32 & 31);
                let mut lo = x0;
                let mut hi = x1;
                let mut edge = 0usize;
                while edge < 3 && lo < hi {
                    let span = clip_edge_pos(tri, edge, lo, hi, py);
                    lo = (span >> 32) as u32 as i32;
                    hi = span as u32 as i32;
                    edge += 1;
                }
                if lo >= hi {
                    continue;
                }
                let by = (ly >> 3) as u32;
                let bx0 = ((lo - tile.x) >> 3) as u32;
                let bx1 = ((hi - 1 - tile.x) >> 3) as u32;
                let row = ly as usize;
                let base = row * TILE_STRIDE;
                let shift = ((ly & 7) as u64) * 8;
                if clean_skip {
                    for bx in bx0..=bx1 {
                        let b = ((by << 2) | bx) as usize & 15;
                        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
                            #[cfg(test)]
                            {
                                cache.hiz_skips += 1;
                            }
                            continue;
                        }
                        let block_x0 = tile.x + (bx as i32) * 8;
                        let seg_lo = lo.max(block_x0);
                        let seg_hi = hi.min(block_x0 + 8);
                        if seg_lo >= seg_hi {
                            continue;
                        }
                        let lx0 = (seg_lo - tile.x) as usize;
                        let lx1 = (seg_hi - tile.x) as usize;
                        let z_const = sanitize_depth(tri.z[0] + tri.depth_bias);
                        fill_color_depth_span(cache, base, lx0, lx1, px, z_const);
                        dirty_c |= row_bit;
                        dirty_d |= row_bit;
                        let c0 = (seg_lo - block_x0) as u64;
                        let width = (seg_hi - seg_lo) as u64;
                        let bits = ((1u64 << (width & 63)) - 1) << (c0 & 63);
                        hiz_written[b] |= bits << (shift & 63);
                        *hiz_blocks |= 1u16 << (b & 15);
                    }
                    continue;
                }
                let row_pass = if CONST_Z {
                    let z_const = sanitize_depth(tri.z[0] + tri.depth_bias);
                    let packed = if lequal {
                        const_z_row_pass::<true>(cache, tile, lo, hi, py, z_const, skip_blocks)
                    } else {
                        const_z_row_pass::<false>(cache, tile, lo, hi, py, z_const, skip_blocks)
                    };
                    #[cfg(test)]
                    {
                        cache.hiz_skips += (packed >> 32) as usize;
                    }
                    packed as u32
                } else {
                    let mut row_pass = 0u32;
                    for bx in bx0..=bx1 {
                        let b = ((by << 2) | bx) as usize & 15;
                        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
                            #[cfg(test)]
                            {
                                cache.hiz_skips += 1;
                            }
                            continue;
                        }
                        let block_x0 = tile.x + (bx as i32) * 8;
                        let seg_lo = lo.max(block_x0);
                        let seg_hi = hi.min(block_x0 + 8);
                        for px_x in seg_lo..seg_hi {
                            let lx = (px_x - tile.x) as usize;
                            let idx = (base + lx) & TILE_MASK;
                            let zl = const_sloped_z(tri, px_x, py);
                            let pass = if lequal {
                                zl <= cache.depth[idx]
                            } else {
                                zl < cache.depth[idx]
                            };
                            if pass {
                                row_pass |= 1u32 << (lx & 31);
                            }
                        }
                    }
                    row_pass
                };
                if row_pass == 0 {
                    continue;
                }
                let missing = row_bit & !cache.loaded_color;
                if missing != 0 {
                    let n = load_color_rows(cache, target, tile, missing);
                    #[cfg(test)]
                    {
                        loaded += n;
                    }
                    #[cfg(not(test))]
                    let _ = n;
                }
                let z_const = if CONST_Z {
                    sanitize_depth(tri.z[0] + tri.depth_bias)
                } else {
                    0.0
                };
                let mut m = row_pass;
                while m != 0 {
                    let lx = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let idx = (base + lx) & TILE_MASK;
                    cache.color[idx] = px;
                    cache.depth[idx] = if CONST_Z {
                        z_const
                    } else {
                        const_sloped_z(tri, tile.x + lx as i32, py)
                    };
                }
                dirty_c |= row_bit;
                dirty_d |= row_bit;
                for bx in bx0..=bx1 {
                    let block_bits = ((row_pass >> ((bx & 3) * 8)) & 0xFF) as u64;
                    if block_bits == 0 {
                        continue;
                    }
                    let b = ((by << 2) | bx) as usize & 15;
                    hiz_written[b] |= block_bits << (shift & 63);
                    *hiz_blocks |= 1u16 << (b & 15);
                }
            }
            cache.dirty_color = dirty_c;
            cache.dirty_depth = dirty_d;
        }
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        self.tighten_hiz(tri);
    }
}
