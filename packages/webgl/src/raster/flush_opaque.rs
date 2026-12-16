// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl<'a> Raster<'a> {
    /// Depth-only flush: writes the early-Z depth for the covered, passed lanes.
    #[inline(never)]
    pub(super) fn flush_native_depth(&mut self, write_mask: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        if !(ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth) {
            return;
        }
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (write_mask >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            let zs = sanitize_depth_lane(self.batch.depth[ql]).to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                cache.depth[idx] = z0;
                cache.depth[(idx + 1) & TILE_MASK] = z1;
                cache.depth[(idx + TILE_STRIDE) & TILE_MASK] = z2;
                cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK] = z3;
                cache.mark_depth_quad(idx);
                continue;
            }
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let px_i = px0 + (li as i32 & 1);
                let py_i = py0 + (li as i32 >> 1);
                let at =
                    ((py_i - tile.y) as usize * TILE_STRIDE + (px_i - tile.x) as usize) & TILE_MASK;
                cache.depth[at] = match li {
                    0 => z0,
                    1 => z1,
                    2 => z2,
                    _ => z3,
                };
                cache.mark_depth(at);
            }
        }
    }

    /// Opaque single-output path: packs all four channels per quad and skips dead lanes.
    #[inline(never)]
    pub(super) fn flush_opaque(&mut self, write_mask: u32) {
        let tile = *self.tile;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        if self.cache.is_none() {
            return;
        }
        let rows = self.batch.rows;
        self.ensure_color_rows(rows);
        let Some(cache) = self.cache.as_deref_mut() else {
            return;
        };
        let batch = &*self.batch;
        let TileCache {
            color,
            depth,
            dirty_color,
            dirty_depth,
            ..
        } = cache;
        let mut dirty_c = *dirty_color;
        let mut dirty_d = *dirty_depth;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (write_mask >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
            );
            let p0 = or_packed_px(p0, alpha_or);
            let p1 = or_packed_px(p1, alpha_or);
            let p2 = or_packed_px(p2, alpha_or);
            let p3 = or_packed_px(p3, alpha_or);
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let (z0, z1, z2, z3) = if write_depth {
                let zs = sanitize_depth_lane(batch.depth[ql]).to_f32s();
                (zs[0], zs[1], zs[2], zs[3])
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                if write_depth {
                    depth[idx] = z0;
                    depth[(idx + 1) & TILE_MASK] = z1;
                    depth[(idx + TILE_STRIDE) & TILE_MASK] = z2;
                    depth[(idx + TILE_STRIDE + 1) & TILE_MASK] = z3;
                    dirty_d |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
                }
                color[idx] = p0;
                color[(idx + 1) & TILE_MASK] = p1;
                color[(idx + TILE_STRIDE) & TILE_MASK] = p2;
                color[(idx + TILE_STRIDE + 1) & TILE_MASK] = p3;
                dirty_c |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if qm & 1 != 0 {
                if write_depth {
                    depth[at0] = z0;
                    dirty_d |= row_mask(at0);
                }
                color[at0] = p0;
                dirty_c |= row_mask(at0);
            }
            if qm & 2 != 0 {
                if write_depth {
                    depth[at1] = z1;
                    dirty_d |= row_mask(at1);
                }
                color[at1] = p1;
                dirty_c |= row_mask(at1);
            }
            if qm & 4 != 0 {
                if write_depth {
                    depth[at2] = z2;
                    dirty_d |= row_mask(at2);
                }
                color[at2] = p2;
                dirty_c |= row_mask(at2);
            }
            if qm & 8 != 0 {
                if write_depth {
                    depth[at3] = z3;
                    dirty_d |= row_mask(at3);
                }
                color[at3] = p3;
                dirty_c |= row_mask(at3);
            }
        }
        *dirty_color = dirty_c;
        *dirty_depth = dirty_d;
    }

    /// Discard + opaque tile-cache draw: inline depth test, then packed bytes. The caller
    /// already proved no stencil or blend, a full color mask, and a single output.
    #[inline(never)]
    pub(super) fn flush_discard_cached(&mut self, alive_bits: u32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let test = ctx.state.depth.test_enabled && ctx.has_depth;
        let write_depth = test && ctx.state.depth.write_mask;
        let func = ctx.state.depth.func;
        let lequal = func == CompareFunc::Lequal;
        let simd_test = test && matches!(func, CompareFunc::Less | CompareFunc::Lequal);
        let alpha_or = if ctx.force_opaque_alpha {
            0xFF00_0000
        } else {
            0
        };
        if self.cache.is_none() {
            return;
        }
        let mut rows = 0u32;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (alive_bits >> (ql * 4)) & 0xF;
            if qm != 0 {
                rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
            }
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut full_quads = 0usize;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let zl = sanitize_depth_lane(batch.depth[ql]);
            let zs = zl.to_f32s();
            let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
            if !ctx.force_opaque_alpha && qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at1 = (idx + 1) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
                let pass = if simd_test {
                    let cur = Lane4::from_f32s(
                        cache.depth[idx],
                        cache.depth[at1],
                        cache.depth[at2],
                        cache.depth[at3],
                    );
                    if lequal { zl.le(cur) } else { zl.lt(cur) }.all_true()
                } else if test {
                    func.test_f32(z0, cache.depth[idx])
                        && func.test_f32(z1, cache.depth[at1])
                        && func.test_f32(z2, cache.depth[at2])
                        && func.test_f32(z3, cache.depth[at3])
                } else {
                    true
                };
                if pass {
                    if write_depth {
                        cache.depth[idx] = z0;
                        cache.depth[at1] = z1;
                        cache.depth[at2] = z2;
                        cache.depth[at3] = z3;
                        cache.mark_depth_quad(idx);
                    }
                    cache.color[idx] = p0;
                    cache.color[at1] = p1;
                    cache.color[at2] = p2;
                    cache.color[at3] = p3;
                    cache.mark_color_quad(idx);
                    full_quads += 1;
                    continue;
                }
            }
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let px_i = px0 + (li as i32 & 1);
                let py_i = py0 + (li as i32 >> 1);
                let at =
                    ((py_i - tile.y) as usize * TILE_STRIDE + (px_i - tile.x) as usize) & TILE_MASK;
                let z = match li {
                    0 => z0,
                    1 => z1,
                    2 => z2,
                    _ => z3,
                };
                if test && !func.test_f32(z, cache.depth[at]) {
                    continue;
                }
                if write_depth {
                    cache.depth[at] = z;
                    cache.mark_depth(at);
                }
                let p = match li {
                    0 => p0,
                    1 => p1,
                    2 => p2,
                    _ => p3,
                };
                cache.color[at] = p;
                cache.mark_color(at);
            }
        }
        #[cfg(test)]
        {
            self.discard_full_quads += full_quads;
        }
        #[cfg(not(test))]
        {
            let _ = full_quads;
        }
    }

    /// General single-output path: unpacks one output per quad, never the full MRT array.
    #[inline(never)]
    pub(super) fn flush_single(&mut self, alive_bits: u32, early: u32, front: bool) {
        let ctx = self.ctx;
        if self.cache.is_none()
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0)
            && !ctx.state.stencil.enabled
            && !ctx.state.depth.test_enabled
            && !ctx.frag_depth
            && ctx.state.color_mask == [true; 4]
        {
            let code = if !ctx.state.blend.enabled {
                0u8
            } else if let Some(kind) = linear_blend_kind(&ctx.state.blend) {
                match kind {
                    LinearBlendKind::SrcAlpha => 1,
                    LinearBlendKind::AlphaOne => 2,
                    LinearBlendKind::KeepAlpha => 3,
                    LinearBlendKind::Premult => 4,
                    LinearBlendKind::OneOne => 5,
                    LinearBlendKind::SrcAlphaOne => 6,
                }
            } else {
                7
            };
            let mask = if ctx.uses_discard {
                alive_bits
            } else {
                alive_bits & early
            };
            if mask != 0 && RGBA8_TARGET_FLUSH[usize::from(code & 7)](self, mask) {
                return;
            }
        }
        let tile = *self.tile;
        if self.cache.is_some()
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0)
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4]
        {
            self.flush_single_cached_color(alive_bits, early, front);
            return;
        }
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
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (alive_bits >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = self.batch.qx[ql];
            let py0 = self.batch.qy[ql];
            let mut m = qm;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let li = i & 3;
                let lane = (lane0 + li) & (LANES_PER_BATCH - 1);
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                let z = sanitize_depth(lane_of(self.batch.depth[ql], li));
                if ctx.uses_discard {
                    if !self.test_px(px, py, z, front) {
                        continue;
                    }
                } else if early & (1 << lane) == 0 {
                    continue;
                }
                let (cr, cg, cb, ca) = if ctx.writes_color {
                    batch_out_rgba(self.batch, 0, lane)
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                self.commit_px_color(px, py, z, front, cr, cg, cb, ca, ctx.color_outputs);
            }
        }
    }

    /// Cached single-output opaque color flush: full color mask, no blend or discard, so the
    /// stencil zpass, depth write, and packed RGBA8 bytes update with no per-pixel dispatch.
    #[inline(never)]
    pub(super) fn flush_single_cached_color(&mut self, alive_bits: u32, early: u32, front: bool) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let mask_all = alive_bits & early;
        let write_depth = self.flush_write_depth;
        let alpha_or = self.flush_alpha_or;
        let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
        let face = *stencil_face(ctx.state, front);
        let stencil_apply = stencil_on && face.write_mask != 0 && face.zpass != StencilOp::Keep;
        if !write_depth && stencil_on && !stencil_apply {
            self.flush_single_cached_stencil_only(mask_all);
            return;
        }
        let rows = self.batch.rows;
        if rows == 0 {
            return;
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut dirty_c = 0u32;
        let mut dirty_d = 0u32;
        let mut dirty_s = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let lane0 = ql * 4;
            let qm = (mask_all >> lane0) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let zs = if write_depth {
                sanitize_depth_lane(batch.depth[ql]).to_f32s()
            } else {
                [0.0; 4]
            };
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at1 = (idx + 1) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
                if write_depth {
                    cache.depth[idx] = zs[0];
                    cache.depth[at1] = zs[1];
                    cache.depth[at2] = zs[2];
                    cache.depth[at3] = zs[3];
                    dirty_d |= row_mask(idx) | row_mask(at2);
                }
                cache.color[idx] = p0;
                cache.color[at1] = p1;
                cache.color[at2] = p2;
                cache.color[at3] = p3;
                dirty_c |= row_mask(idx) | row_mask(at2);
                if stencil_on {
                    dirty_s |= row_mask(idx) | row_mask(at2);
                    if stencil_apply {
                        flush_cached_stencil_masked(cache, &face, px0, py0, tile, 0xF);
                    }
                }
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if stencil_on {
                dirty_s |= quad_row_mask(py0, tile.y, qm);
                if stencil_apply {
                    flush_cached_stencil_masked(cache, &face, px0, py0, tile, qm);
                }
            }
            if qm & 1 != 0 {
                if write_depth {
                    cache.depth[at0] = zs[0];
                    dirty_d |= row_mask(at0);
                }
                cache.color[at0] = p0;
                dirty_c |= row_mask(at0);
            }
            if qm & 2 != 0 {
                if write_depth {
                    cache.depth[at1] = zs[1];
                    dirty_d |= row_mask(at1);
                }
                cache.color[at1] = p1;
                dirty_c |= row_mask(at1);
            }
            if qm & 4 != 0 {
                if write_depth {
                    cache.depth[at2] = zs[2];
                    dirty_d |= row_mask(at2);
                }
                cache.color[at2] = p2;
                dirty_c |= row_mask(at2);
            }
            if qm & 8 != 0 {
                if write_depth {
                    cache.depth[at3] = zs[3];
                    dirty_d |= row_mask(at3);
                }
                cache.color[at3] = p3;
                dirty_c |= row_mask(at3);
            }
        }
        cache.dirty_color |= dirty_c;
        cache.dirty_depth |= dirty_d;
        cache.dirty_stencil |= dirty_s;
    }

    /// Cached color-only flush for a stencil-tested draw that leaves stencil and depth bytes
    /// unchanged; marks both color and stencil rows dirty exactly like the general commit.
    #[inline(never)]
    pub(super) fn flush_single_cached_stencil_only(&mut self, mask_all: u32) {
        let tile = *self.tile;
        let alpha_or = self.flush_alpha_or;
        let rows = self.batch.rows;
        if rows == 0 {
            return;
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let mut dirty_c = 0u32;
        let mut dirty_s = 0u32;
        for q in 0..batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (mask_all >> (ql * 4)) & 0xF;
            if qm == 0 {
                continue;
            }
            let [p0, p1, p2, p3] = pack_rgba8_quad_or(
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                alpha_or,
            );
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            if qm == 0xF {
                let idx =
                    ((py0 - tile.y) as usize * TILE_STRIDE + (px0 - tile.x) as usize) & TILE_MASK;
                let at2 = (idx + TILE_STRIDE) & TILE_MASK;
                cache.color[idx] = p0;
                cache.color[(idx + 1) & TILE_MASK] = p1;
                cache.color[at2] = p2;
                cache.color[(at2 + 1) & TILE_MASK] = p3;
                dirty_c |= row_mask(idx) | row_mask(at2);
                dirty_s |= row_mask(idx) | row_mask(at2);
                continue;
            }
            let row0 = (py0 - tile.y) * TILE_STRIDE as i32;
            let row1 = (py0 + 1 - tile.y) * TILE_STRIDE as i32;
            let at0 = (row0 + (px0 - tile.x)) as usize & TILE_MASK;
            let at1 = (row0 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            let at2 = (row1 + (px0 - tile.x)) as usize & TILE_MASK;
            let at3 = (row1 + (px0 + 1 - tile.x)) as usize & TILE_MASK;
            if qm & 1 != 0 {
                cache.color[at0] = p0;
                dirty_c |= row_mask(at0);
                dirty_s |= row_mask(at0);
            }
            if qm & 2 != 0 {
                cache.color[at1] = p1;
                dirty_c |= row_mask(at1);
                dirty_s |= row_mask(at1);
            }
            if qm & 4 != 0 {
                cache.color[at2] = p2;
                dirty_c |= row_mask(at2);
                dirty_s |= row_mask(at2);
            }
            if qm & 8 != 0 {
                cache.color[at3] = p3;
                dirty_c |= row_mask(at3);
                dirty_s |= row_mask(at3);
            }
        }
        cache.dirty_color |= dirty_c;
        cache.dirty_stencil |= dirty_s;
    }
}
