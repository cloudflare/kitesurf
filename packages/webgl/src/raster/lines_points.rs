// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Scratch slot in the idle `Batch::affine_row` for one point row's `gl_PointCoord.y`;
/// cached quad columns use slots `0..32` and the row lane uses slot `32`.
const POINT_ROW_PC_Y_SLOT: usize = 32;
/// Point columns whose `gl_PointCoord.x` lane fits in the cached affine scratch slots.
const POINT_PC_CACHED_COLS: usize = 32;

impl<'a> Raster<'a> {
    /// Packs point sprites into 2x2 quads so up to 16 pixels share one `vm.run` batch.
    /// Points batch across the draw unless a depth-tested sprite overlaps pending quads.
    #[inline(never)]
    pub(super) fn draw_points(
        &mut self,
        vertices: &[f32],
        stride: usize,
        budget: &mut usize,
    ) -> bool {
        let ctx = self.ctx;
        let state = ctx.state;
        let clip = ctx.clip;
        let clip_x0 = clip.x;
        let clip_y0 = clip.y;
        let clip_x1 = clip.x + clip.w;
        let clip_y1 = clip.y + clip.h;
        let height = ctx.height;
        let vary_stride = ctx.vary_stride;
        let builtin_mask = ctx.builtin_mask;
        let point_mask =
            builtin_mask & ((1 << builtin_id::POINT_COORD_X) | (1 << builtin_id::POINT_COORD_Y));
        let early_test = ctx.has_pixel_test && !ctx.uses_discard;
        let need_frag_w = builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0;
        let need_frag_x = builtin_mask & (1 << builtin_id::FRAG_COORD_X) != 0;
        let need_frag_y = builtin_mask & (1 << builtin_id::FRAG_COORD_Y) != 0;
        let frag_flags =
            u32::from(need_frag_w) | (u32::from(need_frag_x) << 1) | (u32::from(need_frag_y) << 2);
        let vp = state.viewport;
        let vp_x = vp.x as f32;
        let vp_y = vp.y as f32;
        let vp_w = vp.w as f32;
        let vp_h = vp.h as f32;
        let range_near = state.depth.range_near;
        let range = state.depth.range_far - range_near;
        let mut budget_left = *budget;
        let mut truncated = false;
        'points: for v in vertices.chunks_exact(stride) {
            if budget_left == 0 {
                truncated = true;
                break;
            }
            let pos_clip = vert_clip(v);
            if !(pos_clip[3] > 0.0
                && pos_clip[2] + pos_clip[3] >= 0.0
                && pos_clip[2] <= pos_clip[3])
            {
                continue;
            }
            let w = pos_clip[3];
            if !w.is_finite() || w <= MIN_CLIP_W {
                continue;
            }
            let inv_w = 1.0 / w;
            let nx = pos_clip[0] * inv_w;
            let ny = pos_clip[1] * inv_w;
            let nz = pos_clip[2] * inv_w;
            let sx = vp_x + (nx * 0.5 + 0.5) * vp_w - state.sample_offset[0];
            let sy_top = height - (vp_y + (ny * 0.5 + 0.5) * vp_h) - state.sample_offset[1];
            let depth = (nz * 0.5 + 0.5) * range + range_near;
            let size = vert_point_size(v);
            if !size.is_finite() {
                continue;
            }
            // Aliased points clamp to the advertised [1, 64] range, never to 0 pixels.
            let size = size.clamp(1.0, MAX_POINT_SIZE);
            let left = sx - size * 0.5;
            let top = sy_top - size * 0.5;
            let x0 = ((left - 0.5).ceil() as i32).max(clip_x0).min(clip_x1);
            let x1 = ((left + size - 0.5).ceil() as i32)
                .max(clip_x0)
                .min(clip_x1);
            let y0 = ((top - 0.5).ceil() as i32).max(clip_y0).min(clip_y1);
            let y1 = ((top + size - 0.5).ceil() as i32).max(clip_y0).min(clip_y1);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let vary = v
                .get(CLIP_HEADER_FLOATS..CLIP_HEADER_FLOATS + vary_stride)
                .unwrap_or(&[]);
            let z = sanitize_depth(depth);
            // A depth-tested sprite that overlaps a queued quad must test against its writes.
            if early_test
                && self.batch.quads > 0
                && self.point_rect_overlaps_pending(x0, x1, y0, y1)
            {
                self.flush();
            }
            // A point rect needs no even alignment, so quads start at the rect corner. Every
            // quad except the odd last column or row is fully covered, so coverage is fixed
            // per column and row instead of recomputed from pixel bounds.
            let width = (x1 - x0) as usize;
            let odd_width = width & 1 != 0;
            let cols = width.div_ceil(2);
            let size_lane = Lane4::splat_f32(size);
            // Reuse the idle triangle affine scratch for each quad column's `gl_PointCoord.x`
            // lane, and divide all four lanes with one exact `f32x4.div` per column. Sprites
            // wider than the cached slots compute their column lane at queue time instead.
            let cache_pc_x = point_mask != 0 && cols <= POINT_PC_CACHED_COLS;
            if cache_pc_x {
                for col in 0..cols {
                    let qx = x0 + (col as i32) * 2;
                    let u0 = qx as f32 + 0.5 - left;
                    let u1 = (qx + 1) as f32 + 0.5 - left;
                    self.batch.affine_row[col] = Lane4::from_f32s(u0, u1, u0, u1).div(size_lane);
                }
            }
            let mut qy = y0;
            'rows: while qy < y1 {
                let row_full = qy + 1 < y1;
                let cov_full: u32 = if row_full { 0xF } else { 0x3 };
                let cov_partial: u32 = if row_full { 0x5 } else { 0x1 };
                let pc_y = if point_mask != 0 {
                    let v0 = qy as f32 + 0.5 - top;
                    let v1 = (qy + 1) as f32 + 0.5 - top;
                    let lane = Lane4::from_f32s(v0, v0, v1, v1).div(size_lane);
                    if cache_pc_x {
                        self.batch.affine_row[POINT_ROW_PC_Y_SLOT] = lane;
                    }
                    lane
                } else {
                    Lane4::zero()
                };
                for col in 0..cols {
                    let qx = x0 + (col as i32) * 2;
                    let cov = if odd_width && col + 1 == cols {
                        cov_partial
                    } else {
                        cov_full
                    };
                    // A discard defers its depth test to the flush, exactly like `shade_one`.
                    let ok = if early_test {
                        let mut bits = 0u32;
                        let mut m = cov;
                        while m != 0 {
                            let i = m.trailing_zeros() as usize;
                            m &= m - 1;
                            let px = qx + (i as i32 & 1);
                            let py = qy + (i as i32 >> 1);
                            if self.test_px(px, py, z, true) {
                                bits |= 1 << i;
                            }
                        }
                        bits
                    } else {
                        cov
                    };
                    if ok != 0 {
                        if budget_left == 0 {
                            truncated = true;
                            break 'rows;
                        }
                        budget_left -= 1;
                        let pc_x = if point_mask != 0 {
                            if cache_pc_x {
                                self.batch.affine_row[col]
                            } else {
                                let u0 = qx as f32 + 0.5 - left;
                                let u1 = (qx + 1) as f32 + 0.5 - left;
                                Lane4::from_f32s(u0, u1, u0, u1).div(size_lane)
                            }
                        } else {
                            Lane4::zero()
                        };
                        self.queue_point_quad(
                            qx, qy, cov, ok, z, inv_w, height, vary, frag_flags, point_mask, pc_x,
                            pc_y,
                        );
                        if self.batch.quads == QUADS_PER_BATCH {
                            self.flush();
                        }
                    }
                }
                qy += 2;
            }
            if truncated {
                break 'points;
            }
        }
        *budget = budget_left;
        self.flush();
        truncated
    }

    /// True when a point's pixel rect overlaps any queued quad's 2x2 cell.
    #[inline(always)]
    pub(super) fn point_rect_overlaps_pending(&self, x0: i32, x1: i32, y0: i32, y1: i32) -> bool {
        for i in 0..self.batch.quads {
            let ql = i & QUAD_MASK;
            let px = self.batch.qx[ql];
            let py = self.batch.qy[ql];
            if px < x1 && px + 2 > x0 && py < y1 && py + 2 > y0 {
                return true;
            }
        }
        false
    }

    /// Fills one batch slot with a point's constant varyings, depth, and builtins.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_point_quad(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        z: f32,
        inv_w: f32,
        height: f32,
        vary: &[f32],
        frag_flags: u32,
        point_mask: u16,
        pc_x: Lane4,
        pc_y: Lane4,
    ) {
        let quads = self.batch.quads;
        let ql = quads & QUAD_MASK;
        if quads == 0 {
            self.batch.front = true;
        }
        for (dst, &value) in self.batch.fs_in.iter_mut().zip(vary) {
            dst.0[ql] = Lane4::splat_bits(value.to_bits());
        }
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = Lane4::splat_f32(z);
        if frag_flags != 0 {
            if frag_flags & 1 != 0 {
                self.batch.inv_w[ql] = Lane4::splat_f32(inv_w);
            }
            if frag_flags & 2 != 0 {
                self.batch.frag_x[ql] = Lane4::from_f32s(
                    qx as f32 + 0.5,
                    qx as f32 + 1.5,
                    qx as f32 + 0.5,
                    qx as f32 + 1.5,
                );
            }
            if frag_flags & 4 != 0 {
                self.batch.frag_y[ql] = Lane4::from_f32s(
                    height - (qy as f32 + 0.5),
                    height - (qy as f32 + 0.5),
                    height - ((qy + 1) as f32 + 0.5),
                    height - ((qy + 1) as f32 + 0.5),
                );
            }
        }
        if point_mask != 0 {
            self.batch.pc_x[ql] = pc_x;
            self.batch.pc_y[ql] = pc_y;
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quads = quads + 1;
    }

    #[inline(never)]
    pub(super) fn draw_lines(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        budget: &mut usize,
    ) -> bool {
        let mut truncated = false;
        match mode {
            PrimitiveMode::Lines => {
                let mut chunks = vertices.chunks_exact(stride);
                while let (Some(a), Some(b)) = (chunks.next(), chunks.next()) {
                    if self.segment(a, b, budget) {
                        truncated = true;
                        break;
                    }
                }
            }
            PrimitiveMode::LineStrip => {
                let mut chunks = vertices.chunks_exact(stride);
                if let Some(mut prev) = chunks.next() {
                    for next in chunks {
                        if self.segment(prev, next, budget) {
                            truncated = true;
                            break;
                        }
                        prev = next;
                    }
                }
            }
            PrimitiveMode::LineLoop => {
                let mut chunks = vertices.chunks_exact(stride);
                if let Some(first) = chunks.next() {
                    let mut prev = first;
                    let mut pairs = 0usize;
                    for next in chunks {
                        pairs += 1;
                        if self.segment(prev, next, budget) {
                            truncated = true;
                            break;
                        }
                        prev = next;
                    }
                    if !truncated && pairs > 0 {
                        truncated = self.segment(prev, first, budget);
                    }
                }
            }
            _ => {}
        }
        // Batched line fragments are queued, so the draw must drain them before returning.
        self.flush();
        #[cfg(test)]
        {
            self.batch.last_line_batched = self.line_batch;
        }
        truncated
    }

    /// Emits one clipped segment, stopping early when the draw's fragment budget runs out.
    pub(super) fn segment(&mut self, a: &[f32], b: &[f32], budget: &mut usize) -> bool {
        if *budget == 0 {
            return true;
        }
        let ctx = self.ctx;
        let slots = ctx.vary_stride;
        let az = a.get(2).copied().unwrap_or(0.0);
        let aw = a.get(3).copied().unwrap_or(0.0);
        let bz = b.get(2).copied().unwrap_or(0.0);
        let bw = b.get(3).copied().unwrap_or(0.0);
        let mut t_lo = 0.0f32;
        let mut t_hi = 1.0f32;
        if !clip_segment_plane(aw - EYE_CLIP_W, bw - EYE_CLIP_W, &mut t_lo, &mut t_hi) {
            return false;
        }
        if !clip_segment_plane(az + aw, bz + bw, &mut t_lo, &mut t_hi) {
            return false;
        }
        if !clip_segment_plane(aw - az, bw - bz, &mut t_lo, &mut t_hi) {
            return false;
        }
        if t_lo > t_hi {
            return false;
        }
        if t_lo == 0.0 {
            for (dst, &src) in self.batch.line_a.iter_mut().zip(a) {
                *dst = src;
            }
        } else {
            for (dst, (&av, &bv)) in self.batch.line_a.iter_mut().zip(a.iter().zip(b.iter())) {
                *dst = av + (bv - av) * t_lo;
            }
        }
        if t_hi == 1.0 {
            for (dst, &src) in self.batch.line_b.iter_mut().zip(b) {
                *dst = src;
            }
        } else {
            for (dst, (&av, &bv)) in self.batch.line_b.iter_mut().zip(a.iter().zip(b.iter())) {
                *dst = av + (bv - av) * t_hi;
            }
        }
        let (Some((p0, z0, iw0)), Some((p1, z1, iw1))) = (
            project_clipped_vertex(&self.batch.line_a, ctx.state, ctx.height),
            project_clipped_vertex(&self.batch.line_b, ctx.state, ctx.height),
        ) else {
            return false;
        };
        let off = ctx.state.sample_offset;
        let p0 = [p0[0] - off[0], p0[1] - off[1]];
        let p1 = [p1[0] - off[0], p1[1] - off[1]];
        let clip = ctx.clip;
        let Some((q0, q1, t0, t1)) = clip_screen_segment(
            p0,
            p1,
            clip.x as f32,
            clip.y as f32,
            (clip.x + clip.w) as f32,
            (clip.y + clip.h) as f32,
        ) else {
            return false;
        };
        let dx = q1[0] - q0[0];
        let dy = q1[1] - q0[1];
        let major = dx.abs().max(dy.abs());
        let steps = major.ceil().max(1.0) as i32;
        let limit = (clip.w + clip.h).max(1) * 2 + 2;
        let steps = steps.min(limit);
        // `lineWidth = 2` must cover two pixels, not three: odd widths center on the
        // sample pixel, even widths take the extra column to the right.
        let w_px = (ctx.state.line_width.max(1.0).round() as i32).clamp(1, MAX_LINE_WIDTH_PX);
        let lo = -((w_px - 1) / 2);
        let hi = w_px / 2;
        let along_y = dx.abs() < dy.abs();
        for e in self.batch.line_last.iter_mut() {
            *e = (i32::MIN, i32::MIN);
        }
        for i in 0..=steps {
            let t = t0 + (t1 - t0) * (i as f32 / steps as f32);
            let x = p0[0] + (p1[0] - p0[0]) * t;
            let y = p0[1] + (p1[1] - p0[1]) * t;
            let cx = x.floor() as i32;
            let cy = y.floor() as i32;
            let wa = (1.0 - t) * iw0;
            let wb = t * iw1;
            let iw = wa + wb;
            let inv = if iw > 0.0 { 1.0 / iw } else { 0.0 };
            // A clipped endpoint's varyings follow its clipped position, so interpolate
            // the clipped vertices; flat slots still take the original provoking vertex.
            for s in 0..slots {
                let value = if ctx.is_flat(s) {
                    vert_varying(b, s)
                } else {
                    let va = vert_varying(&self.batch.line_a, s);
                    let vb = vert_varying(&self.batch.line_b, s);
                    (wa * va + wb * vb) * inv
                };
                if let Some(dst) = self.batch.line_vary.get_mut(s) {
                    *dst = value;
                }
            }
            let z = z0 + (z1 - z0) * t;
            for off in lo..=hi {
                let (px, py) = if along_y {
                    (cx + off, cy)
                } else {
                    (cx, cy + off)
                };
                let slot = ((off + 4) as usize) & 15;
                if self.batch.line_last[slot] == (px, py) {
                    continue;
                }
                self.batch.line_last[slot] = (px, py);
                if px < clip.x || px >= clip.x + clip.w || py < clip.y || py >= clip.y + clip.h {
                    continue;
                }
                if *budget == 0 {
                    return true;
                }
                *budget -= 1;
                if self.line_batch {
                    self.queue_line_pixel(px, py, z, iw);
                } else {
                    self.shade_one(px, py, z, iw, true, [0.0, 0.0]);
                }
            }
        }
        false
    }

    /// Queues one line fragment into a 2x2 quad slot of the shared 16-lane batch.
    /// A pixel maps to one `(origin, lane)` pair, so a repeated pixel flushes first.
    pub(super) fn queue_line_pixel(&mut self, px: i32, py: i32, depth: f32, inv_w: f32) {
        let ctx = self.ctx;
        let qx = px & !1;
        let qy = py & !1;
        let lane = ((px & 1) | ((py & 1) << 1)) as usize;
        let mut slot = None;
        for i in 0..self.batch.quads {
            if self.batch.quad_keys.get(i).copied() == Some(quad_key(qx, qy)) {
                let bit = 1u32 << (i * 4 + lane);
                if self.batch.cov & bit != 0 {
                    // Same pixel already queued: drain it so its depth and blend land first.
                    self.flush();
                } else {
                    slot = Some(i);
                }
                break;
            }
        }
        if slot.is_none() && self.batch.quads == QUADS_PER_BATCH {
            self.flush();
        }
        let z = sanitize_depth(depth);
        // Non-discard lines test depth before the shader, exactly like `shade_one`.
        if !ctx.uses_discard && ctx.has_pixel_test && !self.test_px(px, py, z, true) {
            return;
        }
        let ql = match slot {
            Some(i) => i & QUAD_MASK,
            None => {
                let i = self.batch.quads & QUAD_MASK;
                if i == 0 {
                    self.batch.front = true;
                }
                self.batch.qx[i] = qx;
                self.batch.qy[i] = qy;
                self.batch.quad_keys[i] = quad_key(qx, qy);
                self.batch.quads = i + 1;
                i
            }
        };
        let mask = Lane4::mask_from_bools([lane == 0, lane == 1, lane == 2, lane == 3]);
        self.batch.depth[ql] = Lane4::select(mask, Lane4::splat_f32(z), self.batch.depth[ql]);
        if ctx.builtin_mask != 0 {
            let h = ctx.height;
            self.batch.inv_w[ql] =
                Lane4::select(mask, Lane4::splat_f32(inv_w), self.batch.inv_w[ql]);
            self.batch.frag_x[ql] = Lane4::select(
                mask,
                Lane4::splat_f32(px as f32 + 0.5),
                self.batch.frag_x[ql],
            );
            self.batch.frag_y[ql] = Lane4::select(
                mask,
                Lane4::splat_f32(h - (py as f32 + 0.5)),
                self.batch.frag_y[ql],
            );
        }
        for s in 0..ctx.vary_stride {
            let v = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
            if let Some(dst) = self.batch.fs_in.get_mut(s) {
                dst.0[ql] = Lane4::select(mask, Lane4::splat_bits(v.to_bits()), dst.0[ql]);
            }
        }
        let bit = 1u32 << (ql * 4 + lane);
        self.batch.cov |= bit;
        if !ctx.uses_discard {
            self.batch.early_ok |= bit;
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn shade_one(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        inv_w: f32,
        front: bool,
        point: [f32; 2],
    ) {
        let ctx = self.ctx;
        let idx = py as usize * self.target.width as usize + px as usize;
        let mut z = sanitize_depth(depth);
        // A `gl_FragDepth` shader can only be tested once it has run.
        let early_test = !ctx.uses_discard && !ctx.frag_depth;
        if early_test && !test_pixel(ctx.state, self.target, idx, z, front) {
            return;
        }
        let mut colors = NO_COLORS;
        if ctx.writes_color {
            if let Some(trivial) = ctx.fast_color {
                let sampled = match trivial {
                    TrivialFragment::Sampled2D {
                        sampler_slot,
                        uv_varying_slot,
                    } => {
                        let s = uv_varying_slot as usize;
                        let u = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
                        let v = self.batch.line_vary.get(s + 1).copied().unwrap_or(0.0);
                        Some(ctx.samplers.sample_2d(
                            sampler_slot,
                            Lane4::splat_f32(u),
                            Lane4::splat_f32(v),
                        ))
                    }
                    _ => None,
                };
                colors[0] = match trivial {
                    TrivialFragment::ConstantColor(bits) => bits.map(f32::from_bits),
                    TrivialFragment::UniformColor { uniform_offset } => {
                        let off = uniform_offset as usize;
                        core::array::from_fn(|c| {
                            ctx.fs_uniforms.get(off + c).copied().unwrap_or(0.0)
                        })
                    }
                    TrivialFragment::VaryingColor { varying_slot } => {
                        let s = varying_slot as usize;
                        core::array::from_fn(|c| {
                            self.batch.line_vary.get(s + c).copied().unwrap_or(0.0)
                        })
                    }
                    TrivialFragment::Sampled2D { .. } => match sampled {
                        Some(s) => core::array::from_fn(|c| s[c].to_f32s()[0]),
                        None => [0.0; 4],
                    },
                };
            } else {
                let stride = ctx.vary_stride;
                for (s, dst) in self.batch.fs_in.iter_mut().enumerate().take(stride) {
                    let v = self.batch.line_vary.get(s).copied().unwrap_or(0.0);
                    *dst = Lane16::splat_u32(v.to_bits());
                }
                let builtins = FragmentBuiltins {
                    frag_coord_x: Lane16::splat_f32(px as f32 + 0.5),
                    frag_coord_y: Lane16::splat_f32(ctx.height - (py as f32 + 0.5)),
                    frag_coord_z: Lane16::splat_f32(z),
                    frag_coord_w: Lane16::splat_f32(inv_w),
                    front_facing: if front {
                        Lane16::all_ones()
                    } else {
                        Lane16::zero()
                    },
                    point_coord_x: Lane16::splat_f32(point[0]),
                    point_coord_y: Lane16::splat_f32(point[1]),
                };
                if !self.vm_ready {
                    self.vm
                        .init_draw(&ctx.program.fs, ctx.fs_uniforms, ctx.samplers);
                    self.vm_ready = true;
                }
                // One pixel per call has no neighbouring lane, so no coarse derivative scale.
                self.vm.set_deriv_scale(1.0);
                let Batch { fs_in, outs, .. } = &mut *self.batch;
                let alive = self.vm.exec_fragment(
                    &ctx.program.fs,
                    ctx.fs_uniforms,
                    ctx.samplers,
                    &builtins,
                    fs_in.as_slice(),
                    mask16(1),
                    &mut outs[..],
                );
                if ctx.uses_discard && alive_bitmask(1, alive) == 0 {
                    return;
                }
                if let Some(thresh) = ctx.state.alpha_to_coverage_threshold {
                    let alpha = self.batch.outs[0][3].to_array()[0];
                    if alpha.is_nan() || alpha < thresh {
                        return;
                    }
                }
                for (o, color) in colors.iter_mut().enumerate().take(ctx.color_outputs) {
                    *color = core::array::from_fn(|c| self.batch.outs[o][c].to_array()[0]);
                }
                if ctx.frag_depth {
                    let written = frag_depth_quad(&*self.batch, 0).to_f32s()[0];
                    z = resolve_frag_depth(written, z);
                }
            }
        }
        if (ctx.uses_discard || ctx.frag_depth)
            && !test_pixel(ctx.state, self.target, idx, z, front)
        {
            return;
        }
        let count = if ctx.writes_color {
            ctx.color_outputs
        } else {
            0
        };
        write_pixel(ctx.state, self.target, idx, z, front, &colors, count);
    }
}
