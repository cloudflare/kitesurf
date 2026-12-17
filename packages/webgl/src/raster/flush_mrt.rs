// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use std::rc::Rc;

impl<'a> Raster<'a> {
    /// MRT path: reached whenever a draw writes more than one color output. Deferred
    /// passes use it on every draw, so it stays out of the cold section.
    #[inline(never)]
    pub(super) fn flush_mrt(&mut self, alive_bits: u32, early: u32, front: bool) {
        if self.flush_mrt_opaque(alive_bits, early, front) {
            return;
        }
        MRT_GENERIC[usize::from(front)](self, alive_bits, early, front);
    }

    /// Per-pixel MRT fallback for blended, stencilled, masked, or unsupported-format draws.
    #[inline(never)]
    pub(super) fn flush_mrt_generic<const FRONT: bool>(&mut self, alive_bits: u32, early: u32) {
        let ctx = self.ctx;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let mut m = (alive_bits >> lane0) & 0xF;
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                let z = sanitize_depth(lane_of(self.batch.depth[ql], li));
                if ctx.uses_discard {
                    if !self.test_px(px, py, z, FRONT) {
                        continue;
                    }
                } else if early & (1 << lane) == 0 {
                    continue;
                }
                self.commit_px_mrt(px, py, z, FRONT, lane, ctx.color_outputs);
            }
        }
    }

    /// Batched opaque MRT flush for full-mask, non-blended `Rgba32F` or linear `Rgba8`
    /// attachments: writes depth and every output straight into its plane with no per-pixel
    /// attachment dispatch.
    #[inline(never)]
    pub(super) fn flush_mrt_opaque(&mut self, alive_bits: u32, early: u32, front: bool) -> bool {
        let ctx = self.ctx;
        let count = ctx.color_outputs;
        if ctx.uses_discard
            || ctx.state.stencil.enabled
            || ctx.state.blend.enabled
            || ctx.state.color_mask != [true; 4]
            || ctx.force_opaque_alpha
            || count == 0
            || count > MAX_MRT_OUTPUTS
        {
            return false;
        }
        for i in 0..count {
            let Some(att) = ctx.state.draw_buffers[i] else {
                return false;
            };
            let supported = match self.target.colors.get(att) {
                Some(Some(ColorPlane::Rgba32F(rc))) => {
                    Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0
                }
                Some(Some(ColorPlane::Rgba8(px))) => !px.srgb,
                _ => false,
            };
            if !supported {
                return false;
            }
        }
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        let write_depth =
            ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth;
        let batch = &*self.batch;
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let variant = usize::from(front);
        let depth_buf: Option<&mut [f32]> = if write_depth {
            depth.as_deref_mut()
        } else {
            None
        };
        if let Some(buf) = depth_buf {
            MRT_DEPTH_LOOP[variant](batch, alive_bits, early, buf, width, height);
        }
        for i in 0..count {
            let Some(att) = ctx.state.draw_buffers[i] else {
                continue;
            };
            match colors.get_mut(att) {
                Some(Some(ColorPlane::Rgba32F(floats))) => {
                    let Some(floats) = Rc::get_mut(floats).map(Vec::as_mut_slice) else {
                        debug_assert!(false, "MRT float plane must be uniquely owned");
                        return false;
                    };
                    MRT_RGBA32F_LOOP[variant](batch, i, alive_bits, early, floats, width, height);
                }
                Some(Some(ColorPlane::Rgba8(px))) if !px.srgb => {
                    MRT_RGBA8_LOOP[variant](
                        batch,
                        i,
                        alive_bits,
                        early,
                        &mut px.bytes,
                        width,
                        height,
                    );
                }
                _ => {}
            }
        }
        true
    }

    /// Single-output late-Z path for `gl_FragDepth`: the shader's depth drives the test.
    #[inline(never)]
    pub(super) fn flush_single_frag_depth(&mut self, alive_bits: u32, front: bool) {
        let ctx = self.ctx;
        let tile = *self.tile;
        if ctx.writes_color && self.cache.is_some() {
            let mut rows = 0u32;
            for q in 0..self.batch.quads {
                let ql = q & QUAD_MASK;
                let qm = (alive_bits >> (ql * 4)) & 0xF;
                if qm != 0 {
                    rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
                }
            }
            self.ensure_color_rows(rows);
        }
        #[cfg(test)]
        let force_scalar = self.force_scalar_frag_depth;
        #[cfg(not(test))]
        let force_scalar = false;
        let fast = !force_scalar
            && !ctx.state.stencil.enabled
            && ctx.has_depth
            && ctx.writes_color
            && ctx.color_outputs == 1
            && !ctx.state.blend.enabled
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
            && ctx.state.draw_buffers[0] == Some(0);
        if fast {
            let code = usize::from(self.cache.is_none());
            if FRAG_DEPTH_FLUSH[code](self, alive_bits) {
                return;
            }
        }
        self.flush_frag_depth_scalar(alive_bits, front, false);
    }

    /// Cold per-pixel fallback for the late-Z paths when the SIMD flush cannot run.
    #[cold]
    #[inline(never)]
    pub(super) fn flush_frag_depth_scalar(&mut self, alive_bits: u32, front: bool, mrt: bool) {
        let ctx = self.ctx;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            macro_rules! lane {
                ($li:expr) => {{
                    let li = $li;
                    if qm & (1 << li) != 0 {
                        let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                        let px = px0 + (li as i32 & 1);
                        let py = py0 + (li as i32 >> 1);
                        let zs_i = depth_lane(self.batch, ql, li);
                        let w_i = frag_depth_lane(self.batch, ql, li);
                        let z = resolve_frag_depth(w_i, sanitize_depth(zs_i));
                        if self.test_px(px, py, z, front) {
                            if mrt {
                                self.commit_px_mrt(px, py, z, front, lane, ctx.color_outputs);
                            } else {
                                let (cr, cg, cb, ca) = if ctx.writes_color {
                                    batch_out_rgba(self.batch, 0, lane)
                                } else {
                                    (0.0, 0.0, 0.0, 0.0)
                                };
                                self.commit_px_color(
                                    px,
                                    py,
                                    z,
                                    front,
                                    cr,
                                    cg,
                                    cb,
                                    ca,
                                    ctx.color_outputs,
                                );
                            }
                        }
                    }
                }};
            }
            lane!(0usize);
            lane!(1usize);
            lane!(2usize);
            lane!(3usize);
        }
    }

    /// Cached SIMD `gl_FragDepth` flush: one compare and one pack per quad into the tile.
    #[inline(never)]
    pub(super) fn flush_single_frag_depth_cached(&mut self, alive_bits: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let state = ctx.state;
        let lequal = state.depth.func == CompareFunc::Lequal;
        let write_depth = state.depth.write_mask;
        let force = ctx.force_opaque_alpha;
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        let mut rows = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let m = (alive_bits >> (ql * 4)) & 0xF;
            if m == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let base =
                ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
            let at0 = base;
            let at1 = (base + 1) & TILE_MASK;
            let at2 = (base + TILE_STRIDE) & TILE_MASK;
            let at3 = (base + TILE_STRIDE + 1) & TILE_MASK;
            let cur = Lane4::from_f32s(
                cache.depth[at0],
                cache.depth[at1],
                cache.depth[at2],
                cache.depth[at3],
            );
            let zs = sanitize_depth_lane(batch.depth[ql]);
            let written = frag_depth_quad(batch, ql);
            let z = resolve_frag_depth_lane(written, zs);
            let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
            let pass = m & cmp.bitmask();
            if pass == 0 {
                continue;
            }
            let zf = z.to_f32s();
            let ats = [at0, at1, at2, at3];
            if write_depth {
                if pass == 0xF {
                    cache.depth[at0] = zf[0];
                    cache.depth[at1] = zf[1];
                    cache.depth[at2] = zf[2];
                    cache.depth[at3] = zf[3];
                } else {
                    let mut dm = pass;
                    while dm != 0 {
                        let li = dm.trailing_zeros() as usize;
                        dm &= dm - 1;
                        cache.depth[ats[li & 3]] = zf[li & 3];
                    }
                }
            }
            let packed = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            if full_mask {
                if pass == 0xF {
                    cache.color[at0] = packed[0];
                    cache.color[at1] = packed[1];
                    cache.color[at2] = packed[2];
                    cache.color[at3] = packed[3];
                } else {
                    let mut cm = pass;
                    while cm != 0 {
                        let li = cm.trailing_zeros() as usize;
                        cm &= cm - 1;
                        cache.color[ats[li & 3]] = packed[li & 3];
                    }
                }
            } else {
                let mut cm = pass;
                while cm != 0 {
                    let li = cm.trailing_zeros() as usize;
                    cm &= cm - 1;
                    let at = ats[li & 3];
                    let dst = u32::from_le_bytes(cache.color[at]);
                    let src = u32::from_le_bytes(packed[li & 3]);
                    cache.color[at] = ((dst & keep) | (src & !keep)).to_le_bytes();
                }
            }
            rows |= quad_row_mask(py0, tile.y, pass);
        }
        if rows != 0 {
            cache.dirty_color |= rows;
            if write_depth {
                cache.dirty_depth |= rows;
            }
        }
    }

    /// Uncached SIMD `gl_FragDepth` flush directly into a linear RGBA8 target.
    pub(super) fn flush_single_frag_depth_target(&mut self, alive_bits: u32) -> bool {
        let ctx = self.ctx;
        let state = ctx.state;
        let batch = &*self.batch;
        let target = &mut *self.target;
        if target.width == 0 || target.height == 0 {
            return false;
        }
        let width = target.width as usize;
        let height = target.height as usize;
        let Some(depth_buf) = target.depth.as_mut() else {
            return false;
        };
        let Some(Some(ColorPlane::Rgba8(px))) = target.colors.get_mut(0) else {
            return false;
        };
        if px.srgb {
            return false;
        }
        let depth_len = width * height;
        let Some(depth_buf) = depth_buf.get_mut(..depth_len) else {
            return false;
        };
        let Some(bytes) = px.bytes.get_mut(..depth_len * 4) else {
            return false;
        };
        let lequal = state.depth.func == CompareFunc::Lequal;
        let write_depth = state.depth.write_mask;
        let force = ctx.force_opaque_alpha;
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        let mut fast_done = 0u32;
        if full_mask {
            for q in 0..batch.quads {
                let ql = q & QUAD_MASK;
                let m = (alive_bits >> (ql * 4)) & 0xF;
                if m == 0 {
                    continue;
                }
                let px0 = batch.qx[ql];
                let py0 = batch.qy[ql];
                if px0 < 0 || py0 < 0 {
                    continue;
                }
                let px0u = px0 as usize;
                let py0u = py0 as usize;
                if px0u + 1 >= width || py0u + 1 >= height {
                    continue;
                }
                fast_done |= 1 << q;
                let base = py0u * width + px0u;
                let top_end = base + 2;
                let bot_start = base + width;
                let bot_end = bot_start + 2;
                if base > top_end
                    || top_end > depth_buf.len()
                    || bot_start > bot_end
                    || bot_end > depth_buf.len()
                {
                    continue;
                }
                let cur = {
                    let top = &depth_buf[base..top_end];
                    let bot = &depth_buf[bot_start..bot_end];
                    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                    {
                        let a = Lane4::from_f32s(top[0], top[1], 0.0, 0.0);
                        let b = Lane4::from_f32s(bot[0], bot[1], 0.0, 0.0);
                        Lane4(core::arch::wasm32::i32x4_shuffle::<0, 1, 4, 5>(a.0, b.0))
                    }
                    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                    {
                        Lane4::from_f32s(top[0], top[1], bot[0], bot[1])
                    }
                };
                let zs = sanitize_depth_lane(batch.depth[ql]);
                let written = frag_depth_quad(batch, ql);
                let z = resolve_frag_depth_lane(written, zs);
                let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
                let pass = m & cmp.bitmask();
                if pass == 0 {
                    continue;
                }
                if write_depth {
                    if pass & 1 != 0 && base < depth_buf.len() {
                        depth_buf[base] = lane_of(z, 0);
                    }
                    if pass & 2 != 0 && base + 1 < depth_buf.len() {
                        depth_buf[base + 1] = lane_of(z, 1);
                    }
                    if pass & 4 != 0 && bot_start < depth_buf.len() {
                        depth_buf[bot_start] = lane_of(z, 2);
                    }
                    if pass & 8 != 0 && bot_start + 1 < depth_buf.len() {
                        depth_buf[bot_start + 1] = lane_of(z, 3);
                    }
                }
                let w = pack_rgba8_quad_or_words(
                    batch.outs[0][0].0[ql],
                    batch.outs[0][1].0[ql],
                    batch.outs[0][2].0[ql],
                    batch.outs[0][3].0[ql],
                    alpha_or,
                );
                if pass == 0xF {
                    let base0 = base * 4;
                    let base0_end = base0 + 8;
                    let base2 = bot_start * 4;
                    let base2_end = base2 + 8;
                    if base0 > base0_end
                        || base0_end > bytes.len()
                        || base2 > base2_end
                        || base2_end > bytes.len()
                    {
                        continue;
                    }
                    let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
                    let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
                    bytes[base0..base0_end].copy_from_slice(&top.to_le_bytes());
                    bytes[base2..base2_end].copy_from_slice(&bot.to_le_bytes());
                } else {
                    let at0 = base * 4;
                    let at1 = (base + 1) * 4;
                    let at2 = bot_start * 4;
                    let at3 = (bot_start + 1) * 4;
                    if pass & 1 != 0 {
                        if let Some(dst) = bytes.get_mut(at0..at0 + 4) {
                            dst.copy_from_slice(&w[0].to_le_bytes());
                        }
                    }
                    if pass & 2 != 0 {
                        if let Some(dst) = bytes.get_mut(at1..at1 + 4) {
                            dst.copy_from_slice(&w[1].to_le_bytes());
                        }
                    }
                    if pass & 4 != 0 {
                        if let Some(dst) = bytes.get_mut(at2..at2 + 4) {
                            dst.copy_from_slice(&w[2].to_le_bytes());
                        }
                    }
                    if pass & 8 != 0 {
                        if let Some(dst) = bytes.get_mut(at3..at3 + 4) {
                            dst.copy_from_slice(&w[3].to_le_bytes());
                        }
                    }
                }
            }
        }
        let general = FRAG_DEPTH_GENERAL[usize::from(lequal)];
        for q in 0..batch.quads {
            if fast_done & (1 << q) != 0 {
                continue;
            }
            let ql = q & QUAD_MASK;
            let m = (alive_bits >> (ql * 4)) & 0xF;
            if m == 0 {
                continue;
            }
            general(
                batch,
                alive_bits,
                q,
                depth_buf,
                bytes,
                width,
                write_depth,
                full_mask,
                keep,
                alpha_or,
            );
        }
        true
    }

    /// MRT sibling of `flush_single_frag_depth`, sharing the shader-driven depth test.
    #[inline(never)]
    pub(super) fn flush_mrt_frag_depth(&mut self, alive_bits: u32, front: bool) {
        self.flush_frag_depth_scalar(alive_bits, front, true);
    }
}
