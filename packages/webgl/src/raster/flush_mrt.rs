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
        let caps = ctx.draw_caps();
        if caps.uses_discard
            || !caps.no_stencil
            || !caps.no_blend
            || !caps.full_color_mask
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
                // `Rgba16F` attachments stay on the generic per-pixel MRT commit path.
                Some(Some(ColorPlane::Rgba16F(_))) => false,
                _ => false,
            };
            if !supported {
                return false;
            }
        }
        let width = self.target.width as usize;
        let height = self.target.height as usize;
        if (alive_bits & early) != 0 {
            self.target.samples_passed = true;
        }
        let write_depth =
            ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth;
        let batch = &*self.batch;
        let RenderTarget { colors, depth, .. } = &mut *self.target;
        let variant = usize::from(front);
        let depth_buf: Option<&mut [f32]> = if write_depth {
            crate::target::depth_plane_mut(depth)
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
        let tile = *self.tile;
        let lequal = self.lequal;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        let force = alpha_or != 0;
        let state = self.ctx.state;
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
        let mut rows = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let m = (alive_bits >> (ql * 4)) & 0xF;
            if m == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let raw = ((py0 - tile.y) as usize * TILE_STRIDE) + (px0 - tile.x) as usize;
            let pair_ok = raw <= TILE_PIXELS - TILE_STRIDE - 2;
            let cur = if pair_ok {
                let top = &cache.depth[raw..raw + 2];
                let bot = &cache.depth[raw + TILE_STRIDE..raw + TILE_STRIDE + 2];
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
            } else {
                let base = raw & TILE_MASK;
                Lane4::from_f32s(
                    cache.depth[base],
                    cache.depth[(base + 1) & TILE_MASK],
                    cache.depth[(base + TILE_STRIDE) & TILE_MASK],
                    cache.depth[(base + TILE_STRIDE + 1) & TILE_MASK],
                )
            };
            let written = frag_depth_quad(batch, ql);
            let z = if written.ne(written).bitmask() == 0 {
                written.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
            } else {
                let zs = sanitize_depth_lane(batch.depth[ql]);
                resolve_frag_depth_lane(written, zs)
            };
            let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
            let pass = m & cmp.bitmask();
            if pass == 0 {
                continue;
            }
            let zf = z.to_f32s();
            if write_depth {
                if pair_ok && pass == 0xF {
                    cache.depth[raw..raw + 2].copy_from_slice(&zf[0..2]);
                    cache.depth[raw + TILE_STRIDE..raw + TILE_STRIDE + 2]
                        .copy_from_slice(&zf[2..4]);
                } else {
                    let base = raw & TILE_MASK;
                    let ats = [
                        base,
                        (base + 1) & TILE_MASK,
                        (base + TILE_STRIDE) & TILE_MASK,
                        (base + TILE_STRIDE + 1) & TILE_MASK,
                    ];
                    let mut dm = pass;
                    while dm != 0 {
                        let li = dm.trailing_zeros() as usize;
                        dm &= dm - 1;
                        cache.depth[ats[li & 3] & TILE_MASK] = zf[li & 3];
                    }
                }
            }
            let w = pack_rgba8_quad_or_words(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            if full_mask {
                if pair_ok && pass == 0xF {
                    let flat = cache.color.as_flattened_mut();
                    let b0 = raw * 4;
                    let b2 = (raw + TILE_STRIDE) * 4;
                    let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
                    let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
                    flat[b0..b0 + 8].copy_from_slice(&top.to_le_bytes());
                    flat[b2..b2 + 8].copy_from_slice(&bot.to_le_bytes());
                    rows |= row_mask(raw) | row_mask(raw + TILE_STRIDE);
                } else {
                    let base = raw & TILE_MASK;
                    let ats = [
                        base,
                        (base + 1) & TILE_MASK,
                        (base + TILE_STRIDE) & TILE_MASK,
                        (base + TILE_STRIDE + 1) & TILE_MASK,
                    ];
                    let mut cm = pass;
                    while cm != 0 {
                        let li = cm.trailing_zeros() as usize;
                        cm &= cm - 1;
                        cache.color[ats[li & 3] & TILE_MASK] = w[li & 3].to_le_bytes();
                    }
                    rows |= quad_row_mask(py0, tile.y, pass);
                }
            } else {
                let base = raw & TILE_MASK;
                let ats = [
                    base,
                    (base + 1) & TILE_MASK,
                    (base + TILE_STRIDE) & TILE_MASK,
                    (base + TILE_STRIDE + 1) & TILE_MASK,
                ];
                let mut cm = pass;
                while cm != 0 {
                    let li = cm.trailing_zeros() as usize;
                    cm &= cm - 1;
                    let at = ats[li & 3] & TILE_MASK;
                    cache_write_packed_masked(cache, at, w[li & 3], keep);
                }
                rows |= quad_row_mask(py0, tile.y, pass);
            }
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
        let state = self.ctx.state;
        let lequal = self.lequal;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        let force = alpha_or != 0;
        let batch = &*self.batch;
        let target = &mut *self.target;
        if target.width == 0 || target.height == 0 {
            return false;
        }
        let width = target.width as usize;
        let height = target.height as usize;
        let Some(depth_buf) = crate::target::depth_plane_mut(&mut target.depth) else {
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
        let full_mask = state.color_mask == [true; 4];
        let keep = color_mask_keep(force_alpha_mask(state.color_mask, force));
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
                let written = frag_depth_quad(batch, ql);
                let z = if written.ne(written).bitmask() == 0 {
                    written.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
                } else {
                    let zs = sanitize_depth_lane(batch.depth[ql]);
                    resolve_frag_depth_lane(written, zs)
                };
                let cmp = if lequal { z.le(cur) } else { z.lt(cur) };
                let pass = m & cmp.bitmask();
                if pass == 0 {
                    continue;
                }
                if write_depth {
                    let zf = z.to_f32s();
                    if pass == 0xF {
                        depth_buf[base..top_end].copy_from_slice(&zf[0..2]);
                        depth_buf[bot_start..bot_end].copy_from_slice(&zf[2..4]);
                    } else {
                        if pass & 1 != 0 {
                            depth_buf[base] = zf[0];
                        }
                        if pass & 2 != 0 {
                            depth_buf[base + 1] = zf[1];
                        }
                        if pass & 4 != 0 {
                            depth_buf[bot_start] = zf[2];
                        }
                        if pass & 8 != 0 {
                            depth_buf[bot_start + 1] = zf[3];
                        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::shader::CompiledProgram;
    use crate::target::DepthState;

    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }
"#;

    type CachedOut = (Vec<[u8; 4]>, Vec<f32>, u32, u32);

    fn test_program() -> CompiledProgram {
        compile_and_link(VS, FS, GlApi::WebGl1, &[]).expect("program links")
    }

    fn cached_state(
        func: CompareFunc,
        write_mask: bool,
        color_mask: [bool; 4],
        force_opaque_alpha: bool,
    ) -> DrawState {
        let mut st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            color_mask,
            force_opaque_alpha,
            ..DrawState::default()
        };
        st.depth = DepthState {
            test_enabled: true,
            write_mask,
            func,
            ..DepthState::default()
        };
        st
    }

    fn setup_batch(batch: &mut Batch, cache: &mut TileCache) {
        batch.quads = 4;
        batch.multi_tri = true;
        let positions = [(0, 0), (30, 30), (31, 31), (0, 0)];
        for (q, &(qx, qy)) in positions.iter().enumerate() {
            batch.qx[q] = qx;
            batch.qy[q] = qy;
            batch.quad_keys[q] = quad_key(qx, qy);
        }
        for (i, d) in cache.depth.iter_mut().enumerate() {
            *d = if i % 5 == 0 { 0.55 } else { 0.85 };
        }
        for (i, px) in cache.color.iter_mut().enumerate() {
            *px = [(i % 251) as u8, 0x40, 0x80, 0x20];
        }
        batch.depth[0] = Lane4::from_f32s(0.4, 0.6, 0.2, 0.95);
        batch.depth[1] = Lane4::from_f32s(0.3, 0.5, 0.7, 0.1);
        batch.depth[2] = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
        batch.depth[3] = Lane4::from_f32s(0.7, 0.8, 0.9, 0.35);
        let slot = frag_out::DEPTH as usize;
        batch.outs[slot / 4][slot % 4].0[0] = Lane4::from_f32s(0.2, 0.9, f32::NAN, -2.0);
        batch.outs[slot / 4][slot % 4].0[1] = Lane4::from_f32s(4.0, f32::INFINITY, 0.25, 0.85);
        batch.outs[slot / 4][slot % 4].0[2] = Lane4::from_f32s(0.3, 0.3, 0.3, 0.3);
        batch.outs[slot / 4][slot % 4].0[3] = Lane4::from_f32s(0.15, 0.7, 0.5, 0.05);
        for q in 0..QUADS_PER_BATCH {
            let base = q as f32 * 0.2;
            batch.outs[0][0].0[q] = Lane4::from_f32s(0.1 + base, 0.3, 0.5, 0.7);
            batch.outs[0][1].0[q] = Lane4::from_f32s(0.2, 0.25 + base, 0.4, 0.6);
            batch.outs[0][2].0[q] = Lane4::from_f32s(0.3, 0.4, 0.5 + base, 0.8);
            batch.outs[0][3].0[q] = Lane4::from_f32s(1.0, 0.5, 0.25, 0.1 + base);
        }
    }

    fn run_cached(
        prog: &CompiledProgram,
        st: &DrawState,
        force_scalar: bool,
        alive: u32,
    ) -> CachedOut {
        let mut target = RenderTarget::new(32, 32, true, true).expect("render target");
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        let mut cache = TileCache {
            loaded_color: u32::MAX,
            ..Default::default()
        };
        setup_batch(&mut batch, &mut cache);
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
        {
            let mut ctx = Box::new(DrawCtx {
                program: prog,
                fs_uniforms: &[],
                samplers: &samplers,
                state: st,
                clip: tile,
                height: 32.0,
                vary_stride: 0,
                flat_mask: 0,
                uses_discard: false,
                fast_color: None,
                fast_rgba: None,
                fast_packed: None,
                color_outputs: 1,
                writes_color: true,
                has_depth: true,
                has_stencil: st.stencil.enabled,
                cache: CachePlan::default(),
                builtin_mask: 0,
                needs_depth: true,
                has_pixel_test: true,
                opaque_direct_color: false,
                color_is_rgba8: true,
                force_opaque_alpha: st.force_opaque_alpha,
                line_batching: false,
                frag_depth: true,
                vrs_2x2: false,
            });
            let mut raster = Raster::new(
                &mut ctx,
                &[],
                &[],
                &mut batch,
                &mut target,
                Some(&mut cache),
                &mut vm,
                None,
                &mut hiz,
                &mut consts,
                &mut tile,
            );
            raster.force_scalar_frag_depth = force_scalar;
            raster.flush_single_frag_depth(alive, true);
        }
        (
            cache.color.to_vec(),
            cache.depth.to_vec(),
            cache.dirty_color,
            cache.dirty_depth,
        )
    }

    #[test]
    fn frag_depth_cached_matches_scalar_across_funcs_masks_and_alpha() {
        let prog = test_program();
        let alive_cases = [
            0xF0FF, 0x00FF, 0x000F, 0x0005, 0x00A0, 0x0100, 0x1000, 0x1034,
        ];
        for &func in &[CompareFunc::Less, CompareFunc::Lequal] {
            for &write_mask in &[true, false] {
                for &force in &[false, true] {
                    for &alive in &alive_cases {
                        let st = cached_state(func, write_mask, [true; 4], force);
                        let fast = run_cached(&prog, &st, false, alive);
                        let slow = run_cached(&prog, &st, true, alive);
                        assert_eq!(
                            fast, slow,
                            "func={func:?} write_mask={write_mask} force={force} alive={alive:#x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn frag_depth_cached_clamps_nonfinite_and_out_of_range_depths() {
        let prog = test_program();
        let st = cached_state(CompareFunc::Less, true, [true; 4], false);
        let out = run_cached(&prog, &st, false, 0x00FF);
        assert_eq!(out.1[0].to_bits(), 0.2f32.to_bits());
        assert_eq!(out.1[1].to_bits(), 0.85f32.to_bits());
        assert_eq!(out.1[32].to_bits(), 0.2f32.to_bits());
        assert_eq!(out.1[33].to_bits(), 0.0f32.to_bits());
        assert_eq!(out.1[990].to_bits(), 0.55f32.to_bits());
        assert_eq!(out.1[991].to_bits(), 0.85f32.to_bits());
        assert_eq!(out.1[1022].to_bits(), 0.25f32.to_bits());
        assert_eq!(out.1[1023].to_bits(), 0.85f32.to_bits());
    }

    #[test]
    fn frag_depth_cached_partial_color_mask_preserves_unmasked_channels() {
        let prog = test_program();
        let st = cached_state(CompareFunc::Less, true, [true, false, true, false], false);
        let out = run_cached(&prog, &st, false, 0x000F);
        assert_eq!(out.0[0][1], 0x40);
        assert_eq!(out.0[0][3], 0x20);
        assert_eq!(out.0[1], [1, 0x40, 0x80, 0x20]);
        assert_eq!(out.0[32][1], 0x40);
        assert_eq!(out.0[32][3], 0x20);
        let forced = cached_state(CompareFunc::Less, true, [false; 4], true);
        let out = run_cached(&prog, &forced, false, 0x000F);
        assert_eq!(out.0[0], [0, 0x40, 0x80, 0xFF]);
        assert_eq!(out.0[1], [1, 0x40, 0x80, 0x20]);
        assert_eq!(out.0[32], [32, 0x40, 0x80, 0xFF]);
        assert_eq!(out.0[33], [33, 0x40, 0x80, 0xFF]);
    }

    #[test]
    fn frag_depth_cached_overlapping_quads_multi_tri_matches_scalar() {
        let prog = test_program();
        let st = cached_state(CompareFunc::Less, true, [true; 4], false);
        let fast = run_cached(&prog, &st, false, 0xF0FF);
        let slow = run_cached(&prog, &st, true, 0xF0FF);
        assert_eq!(fast, slow);
        assert_eq!(fast.1[0].to_bits(), 0.15f32.to_bits());
        assert_eq!(fast.1[1].to_bits(), 0.7f32.to_bits());
        assert_eq!(fast.1[32].to_bits(), 0.2f32.to_bits());
        assert_eq!(fast.1[33].to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn frag_depth_cached_greater_uses_scalar_reference_and_matches() {
        let prog = test_program();
        let st = cached_state(CompareFunc::Greater, true, [true; 4], false);
        let fast = run_cached(&prog, &st, false, 0x00FF);
        let slow = run_cached(&prog, &st, true, 0x00FF);
        assert_eq!(fast, slow);
        assert_eq!(fast.1[0].to_bits(), 0.55f32.to_bits());
        assert_eq!(fast.1[1].to_bits(), 0.9f32.to_bits());
        assert_eq!(fast.1[2].to_bits(), 0.85f32.to_bits());
        assert_eq!(fast.1[3].to_bits(), 0.85f32.to_bits());
    }
}
