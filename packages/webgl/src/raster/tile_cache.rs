// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl Default for HizState {
    fn default() -> Self {
        Self {
            written: [0; 16],
            written_z: [0.0; 16],
            tri_blocks: 0,
            tainted: false,
        }
    }
}

impl Default for TileCache {
    fn default() -> Self {
        Self {
            color: [[0; 4]; TILE_PIXELS],
            depth: core::array::from_fn(|_| 1.0),
            stencil: [0; TILE_PIXELS],
            dirty_color: 0,
            dirty_depth: 0,
            dirty_stencil: 0,
            loaded_color: 0,
            hiz_max: [1.0; 16],
            hiz_valid: false,
            hiz_full: false,
            depth_clean: false,
            #[cfg(test)]
            corrupt_hiz: false,
            #[cfg(test)]
            hiz_skips: 0,
        }
    }
}

/// Single-bit row mask of a tile-local pixel index.
#[inline(always)]
pub(super) fn row_mask(idx: usize) -> u32 {
    1u32 << ((idx / TILE_STRIDE) & (TILE_SIZE as usize - 1))
}

/// Bit-per-row mask for the tile-local rows `[lo, hi)`, clamped to the tile.
#[inline(always)]
pub(super) fn row_range_mask(lo: usize, hi: usize) -> u32 {
    let lo = lo.min(TILE_SIZE as usize);
    let hi = hi.min(TILE_SIZE as usize);
    if lo >= hi {
        return 0;
    }
    let upper = if hi >= TILE_SIZE as usize {
        !0u32
    } else {
        (1u32 << hi) - 1
    };
    let lower = if lo == 0 { 0 } else { (1u32 << lo) - 1 };
    upper & !lower
}

/// Byte length of one full-width RGBA8 tile row.
const TILE_COLOR_ROW_BYTES: usize = TILE_STRIDE * 4;

/// Tile-local rows touched by quad lanes in `qm`, tolerating an out-of-tile first row.
#[inline(always)]
pub(super) fn quad_row_mask(py0: i32, tile_y: i32, qm: u32) -> u32 {
    let r0 = (py0 - tile_y) as u32;
    let r1 = r0.wrapping_add(1);
    let b0 = u32::from(r0 < TILE_SIZE as u32) << (r0 & 31);
    let b1 = u32::from(r1 < TILE_SIZE as u32) << (r1 & 31);
    let m0 = 0u32.wrapping_sub(u32::from(qm & 0b0011 != 0));
    let m1 = 0u32.wrapping_sub(u32::from(qm & 0b1100 != 0));
    (b0 & m0) | (b1 & m1)
}

/// One lane of a quad vector, selected without a dynamically indexed array.
#[inline(always)]
pub(super) fn lane_of(v: Lane4, lane: usize) -> f32 {
    let f = v.to_f32s();
    match lane & 3 {
        0 => f[0],
        1 => f[1],
        2 => f[2],
        _ => f[3],
    }
}

/// One lane of a 16-lane vector, selected without a dynamically indexed array.
#[inline(always)]
pub(super) fn lane16_of(v: &Lane16, lane: usize) -> f32 {
    let quad = match (lane >> 2) & 3 {
        0 => v.0[0],
        1 => v.0[1],
        2 => v.0[2],
        _ => v.0[3],
    };
    lane_of(quad, lane)
}

impl TileCache {
    /// Forgets which rows the previous tile dirtied, before the next tile loads.
    #[inline(always)]
    pub(super) fn reset_dirty(&mut self) {
        self.dirty_color = 0;
        self.dirty_depth = 0;
        self.dirty_stencil = 0;
        self.loaded_color = 0;
        self.hiz_valid = false;
        self.hiz_full = false;
        self.depth_clean = false;
        #[cfg(test)]
        {
            self.hiz_skips = 0;
        }
    }

    #[inline(always)]
    pub(super) fn mark_color(&mut self, idx: usize) {
        self.dirty_color |= row_mask(idx);
    }

    #[inline(always)]
    pub(super) fn mark_depth(&mut self, idx: usize) {
        self.dirty_depth |= row_mask(idx);
    }

    #[inline(always)]
    pub(super) fn mark_stencil(&mut self, idx: usize) {
        self.dirty_stencil |= row_mask(idx);
    }

    /// Marks both rows of a 2x2 quad whose top-left pixel index is `idx`.
    #[inline(always)]
    pub(super) fn mark_color_quad(&mut self, idx: usize) {
        self.dirty_color |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
    }

    /// Marks both rows of a 2x2 quad whose top-left pixel index is `idx`.
    #[inline(always)]
    pub(super) fn mark_depth_quad(&mut self, idx: usize) {
        self.dirty_depth |= row_mask(idx) | row_mask((idx + TILE_STRIDE) & TILE_MASK);
    }
}

/// Tile-cache variant of `test_pixel`; absent target planes are skipped.
#[inline(always)]
pub(super) fn test_pixel_cache(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
) -> bool {
    let idx = idx & TILE_MASK;
    let state = ctx.state;
    if state.stencil.enabled && ctx.has_stencil {
        let face = stencil_face(state, front);
        let cur = cache.stencil[idx];
        if !stencil_test(face, cur) {
            if face.fail != StencilOp::Keep && face.write_mask != 0 {
                cache.stencil[idx] =
                    stencil_write(cur, face.fail.apply(cur, face.ref_val), face.write_mask);
                cache.mark_stencil(idx);
            }
            return false;
        }
    }
    if state.depth.test_enabled
        && ctx.has_depth
        && !state.depth.func.test_f32(depth, cache.depth[idx])
    {
        if state.stencil.enabled && ctx.has_stencil {
            let face = stencil_face(state, front);
            if face.zfail != StencilOp::Keep && face.write_mask != 0 {
                let cur = cache.stencil[idx];
                cache.stencil[idx] =
                    stencil_write(cur, face.zfail.apply(cur, face.ref_val), face.write_mask);
                cache.mark_stencil(idx);
            }
        }
        return false;
    }
    true
}

/// Applies one stencil zpass op to a cache pixel without changing the dirty row bits.
#[inline(always)]
pub(super) fn stencil_zpass_at(cache: &mut TileCache, face: &StencilFace, idx: usize) {
    let cur = cache.stencil[idx];
    let next = face.zpass.apply(cur, face.ref_val);
    cache.stencil[idx] = stencil_write(cur, next, face.write_mask);
}

/// Applies a cached stencil zpass to the lanes in `qm` of one quad; cold since most draws
/// leave the stencil write mask at zero.
#[cold]
#[inline(never)]
pub(super) fn flush_cached_stencil_masked(
    cache: &mut TileCache,
    face: &StencilFace,
    qx: i32,
    qy: i32,
    tile: Rect,
    qm: u32,
) {
    let mut m = qm;
    while m != 0 {
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = qx + (i as i32 & 1);
        let py = qy + (i as i32 >> 1);
        let idx = ((py - tile.y) as usize * TILE_STRIDE + (px - tile.x) as usize) & TILE_MASK;
        stencil_zpass_at(cache, face, idx);
    }
}

/// Stencil zpass and depth write for a fragment that already passed the tests.
#[inline(always)]
pub(super) fn cache_commit_planes(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
) {
    let idx = idx & TILE_MASK;
    let state = ctx.state;
    if state.stencil.enabled && ctx.has_stencil {
        let face = stencil_face(state, front);
        if face.zpass != StencilOp::Keep && face.write_mask != 0 {
            let cur = cache.stencil[idx];
            cache.stencil[idx] =
                stencil_write(cur, face.zpass.apply(cur, face.ref_val), face.write_mask);
            cache.mark_stencil(idx);
        }
    }
    if state.depth.test_enabled && state.depth.write_mask && ctx.has_depth {
        cache.depth[idx] = depth;
        cache.mark_depth(idx);
    }
}

#[inline(always)]
pub(super) fn cache_read_rgba(cache: &TileCache, idx: usize) -> [f32; 4] {
    div_255(Lane4::from_u8x4(cache.color[idx & TILE_MASK])).to_f32s()
}

/// Byte mask of the channels a write leaves untouched (`0xFF` for disabled lanes).
#[inline(always)]
pub(super) fn color_mask_keep(mask: [bool; 4]) -> u32 {
    u32::from_le_bytes([
        if mask[0] { 0 } else { 0xFF },
        if mask[1] { 0 } else { 0xFF },
        if mask[2] { 0 } else { 0xFF },
        if mask[3] { 0 } else { 0xFF },
    ])
}

/// Branchless masked write of one RGBA8 pixel into the tile cache.
#[inline(always)]
pub(super) fn cache_write_rgba(cache: &mut TileCache, idx: usize, rgba: [f32; 4], mask: [bool; 4]) {
    cache.mark_color(idx);
    let px = &mut cache.color[idx & TILE_MASK];
    let src = u32::from_le_bytes(pack_u8x4(rgba));
    let keep = color_mask_keep(mask);
    let dst = u32::from_le_bytes(*px);
    *px = ((dst & keep) | (src & !keep)).to_le_bytes();
}

/// Writes one pre-packed RGBA8 pixel through a precomputed byte mask into the tile cache.
#[inline(always)]
pub(super) fn cache_write_packed_masked(cache: &mut TileCache, idx: usize, word: u32, keep: u32) {
    let px = &mut cache.color[idx & TILE_MASK];
    let dst = u32::from_le_bytes(*px);
    *px = ((dst & keep) | (word & !keep)).to_le_bytes();
}

/// Writes one packed RGBA8 pixel through a precomputed keep mask into a byte plane.
#[inline(always)]
pub(super) fn write_rgba8_px_masked(bytes: &mut [u8], idx: usize, px: [u8; 4], keep: u32) {
    let base = idx * 4;
    if let Some(dst) = bytes.get_mut(base..base + 4) {
        let cur = [dst[0], dst[1], dst[2], dst[3]];
        let out =
            ((u32::from_le_bytes(cur) & keep) | (u32::from_le_bytes(px) & !keep)).to_le_bytes();
        dst.copy_from_slice(&out);
    }
}

/// Partial-mask or out-of-bounds `gl_FragDepth` target quad, outlined so the full-quad
/// SIMD flush keeps one compact frame.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn flush_frag_depth_target_quad_general<const LEQUAL: bool>(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    let ql = q & QUAD_MASK;
    let m = (alive_bits >> (ql * 4)) & 0xF;
    if m == 0 {
        return;
    }
    let px0 = batch.qx[ql];
    let py0 = batch.qy[ql];
    let px0u = px0 as usize;
    let row0 = (py0 as usize) * width;
    let row1 = row0 + width;
    let base = row0 + px0u;
    let (i0, i1, i2, i3) = if m == 0xF {
        (base, base + 1, row1 + px0u, row1 + px0u + 1)
    } else {
        (
            if m & 1 != 0 { base } else { 0 },
            if m & 2 != 0 { base + 1 } else { 0 },
            if m & 4 != 0 { row1 + px0u } else { 0 },
            if m & 8 != 0 { row1 + px0u + 1 } else { 0 },
        )
    };
    let cur = Lane4::from_f32s(depth_buf[i0], depth_buf[i1], depth_buf[i2], depth_buf[i3]);
    let written = frag_depth_quad(batch, ql);
    let z = if written.ne(written).bitmask() == 0 {
        written.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
    } else {
        let zs = sanitize_depth_lane(batch.depth[ql]);
        resolve_frag_depth_lane(written, zs)
    };
    let cmp = if LEQUAL { z.le(cur) } else { z.lt(cur) };
    let pass = m & cmp.bitmask();
    if pass == 0 {
        return;
    }
    let idxs = [i0, i1, i2, i3];
    if write_depth {
        let zf = z.to_f32s();
        if pass == 0xF {
            if let Some(dst) = depth_buf.get_mut(i0..i0 + 2) {
                dst.copy_from_slice(&zf[0..2]);
            } else {
                depth_buf[i0] = zf[0];
                depth_buf[i1] = zf[1];
            }
            if let Some(dst) = depth_buf.get_mut(i2..i2 + 2) {
                dst.copy_from_slice(&zf[2..4]);
            } else {
                depth_buf[i2] = zf[2];
                depth_buf[i3] = zf[3];
            }
        } else {
            let mut dm = pass;
            while dm != 0 {
                let li = dm.trailing_zeros() as usize;
                dm &= dm - 1;
                depth_buf[idxs[li & 3]] = zf[li & 3];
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
        if pass == 0xF {
            let top = (u64::from(w[1]) << 32) | u64::from(w[0]);
            let bot = (u64::from(w[3]) << 32) | u64::from(w[2]);
            let base0 = i0 * 4;
            if let Some(dst) = bytes.get_mut(base0..base0 + 8) {
                dst.copy_from_slice(&top.to_le_bytes());
            } else {
                for li in 0..2 {
                    let base = idxs[li] * 4;
                    if let Some(dst) = bytes.get_mut(base..base + 4) {
                        dst.copy_from_slice(&w[li].to_le_bytes());
                    }
                }
            }
            let base2 = i2 * 4;
            if let Some(dst) = bytes.get_mut(base2..base2 + 8) {
                dst.copy_from_slice(&bot.to_le_bytes());
            } else {
                for li in 2..4 {
                    let base = idxs[li] * 4;
                    if let Some(dst) = bytes.get_mut(base..base + 4) {
                        dst.copy_from_slice(&w[li].to_le_bytes());
                    }
                }
            }
        } else {
            let mut cm = pass;
            while cm != 0 {
                let li = cm.trailing_zeros() as usize;
                cm &= cm - 1;
                let base = idxs[li & 3] * 4;
                if let Some(dst) = bytes.get_mut(base..base + 4) {
                    dst.copy_from_slice(&w[li & 3].to_le_bytes());
                }
            }
        }
    } else {
        let mut cm = pass;
        while cm != 0 {
            let li = cm.trailing_zeros() as usize;
            cm &= cm - 1;
            let px_word = w[li & 3].to_le_bytes();
            write_rgba8_px_masked(bytes, idxs[li & 3], px_word, keep);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn frag_depth_target_general_less(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    flush_frag_depth_target_quad_general::<false>(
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

#[allow(clippy::too_many_arguments)]
pub(super) fn frag_depth_target_general_lequal(
    batch: &Batch,
    alive_bits: u32,
    q: usize,
    depth_buf: &mut [f32],
    bytes: &mut [u8],
    width: usize,
    write_depth: bool,
    full_mask: bool,
    keep: u32,
    alpha_or: u32,
) {
    flush_frag_depth_target_quad_general::<true>(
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

pub(super) type FragDepthGeneralFn = for<'a, 'b, 'c> fn(
    &'a Batch,
    u32,
    usize,
    &'b mut [f32],
    &'c mut [u8],
    usize,
    bool,
    bool,
    u32,
    u32,
);

/// `0` = `LESS`, `1` = `LEQUAL` partial-quad fallback.
pub(super) const FRAG_DEPTH_GENERAL: [FragDepthGeneralFn; 2] = [
    frag_depth_target_general_less,
    frag_depth_target_general_lequal,
];

/// Cold cached blend commit: builds the scalar RGBA arrays out of the caller's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cache_blend_pixel(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    let force = ctx.force_opaque_alpha;
    let dst = cache_read_rgba(cache, idx);
    let out = force_alpha(blend_rgba([r, g, b, a], dst, &ctx.state.blend), force);
    let mask = force_alpha_mask(ctx.state.color_mask, force);
    cache_write_rgba(cache, idx, out, mask);
}

/// Cold masked cached color commit: writes one packed pixel through a precomputed mask.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cache_write_masked(
    cache: &mut TileCache,
    idx: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    keep: u32,
    alpha_or: u32,
) {
    let src = u32::from_le_bytes(pack_u8x4_scalar(r, g, b, a)) | alpha_or;
    let idx = idx & TILE_MASK;
    cache.dirty_color |= row_mask(idx);
    let px = &mut cache.color[idx];
    let dst = u32::from_le_bytes(*px);
    *px = ((dst & keep) | (src & !keep)).to_le_bytes();
}

/// Tile-cache variant of `write_pixel`; the cache only holds draw buffer 0.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_cache(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    color_count: usize,
) {
    cache_commit_planes(ctx, cache, idx, depth, front);
    if color_count == 0 || ctx.state.draw_buffers[0] != Some(0) {
        return;
    }
    if ctx.state.blend.enabled {
        cache_blend_pixel(ctx, cache, idx, r, g, b, a);
    } else if ctx.state.color_mask == [true; 4] {
        let mut px = pack_u8x4_scalar(r, g, b, a);
        if ctx.force_opaque_alpha {
            px[3] = 255;
        }
        cache.color[idx & TILE_MASK] = px;
        cache.mark_color(idx);
    } else {
        let force = ctx.force_opaque_alpha;
        let keep = color_mask_keep(force_alpha_mask(ctx.state.color_mask, force));
        let alpha_or = if force { 0xFF00_0000 } else { 0 };
        cache_write_masked(cache, idx, r, g, b, a, keep, alpha_or);
    }
}

/// Path B commit: writes pre-packed bytes when blending and masking are inactive.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_cache_fast(
    ctx: &DrawCtx,
    cache: &mut TileCache,
    idx: usize,
    depth: f32,
    front: bool,
    color: [f32; 4],
    packed: [u8; 4],
    color_count: usize,
) {
    cache_commit_planes(ctx, cache, idx, depth, front);
    if color_count == 0 || ctx.state.draw_buffers[0] != Some(0) {
        return;
    }
    if !ctx.state.blend.enabled && ctx.state.color_mask == [true; 4] {
        cache.color[idx & TILE_MASK] = packed;
        cache.mark_color(idx);
    } else {
        let force = ctx.force_opaque_alpha;
        let dst = cache_read_rgba(cache, idx);
        let out = force_alpha(blend_rgba(color, dst, &ctx.state.blend), force);
        let mask = force_alpha_mask(ctx.state.color_mask, force);
        cache_write_rgba(cache, idx, out, mask);
    }
}

/// Loads the requested tile-local color rows from the clean clear value or color plane.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn load_color_rows(
    cache: &mut TileCache,
    target: &RenderTarget,
    tile: Rect,
    missing: u32,
) -> usize {
    load_color_rows_cols(cache, target, tile, missing, 0, TILE_SIZE)
}

/// Loads the requested tile-local color rows clipped to columns `[col_min, col_max)`.
pub(super) fn load_color_rows_cols(
    cache: &mut TileCache,
    target: &RenderTarget,
    tile: Rect,
    mut missing: u32,
    col_min: i32,
    col_max: i32,
) -> usize {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let col_lo = col_min.clamp(0, tw as i32) as usize;
    let col_hi = col_max.clamp(col_lo as i32, tw as i32) as usize;
    let cols = col_hi - col_lo;
    if cols == 0 {
        cache.loaded_color |= missing;
        return 0;
    }
    let full_cols = col_lo == 0 && col_hi == tw;
    let width = target.width as usize;
    // Only a tile aligned to the 32x32 grid maps to one clean bit; any offset stays a load.
    let grid_aligned = (tile.x & (TILE_SIZE - 1)) == 0 && (tile.y & (TILE_SIZE - 1)) == 0;
    let gx = (tile.x / TILE_SIZE) as usize;
    let gy = (tile.y / TILE_SIZE) as usize;
    let clean = grid_aligned && target.is_color0_tile_clean(gx, gy);
    let clear = if clean {
        target.clear_color0_val()
    } else {
        [0; 4]
    };
    let plane = match target.colors[0].as_ref() {
        Some(ColorPlane::Rgba8(plane)) if !clean => Some(plane),
        _ => None,
    };
    let mut loaded = 0usize;
    if clean {
        while missing != 0 {
            let r = missing.trailing_zeros() as usize;
            missing &= missing - 1;
            let dst = r * TILE_STRIDE + col_lo;
            if let Some(row) = cache.color.get_mut(dst..dst + cols) {
                row.fill(clear);
            }
            cache.loaded_color |= 1u32 << r;
            loaded += 1;
        }
    } else if let Some(plane) = plane {
        if tile.x >= 0 && full_cols && tw == TILE_STRIDE {
            let row_bytes = width * 4;
            let x_byte = tile.x as usize * 4;
            while missing != 0 {
                let r = missing.trailing_zeros() as usize;
                missing &= missing - 1;
                let dst = r * TILE_COLOR_ROW_BYTES;
                let src = (tile.y as usize + r) * row_bytes + x_byte;
                if let (Some(dst_row), Some(src_row)) = (
                    cache
                        .color
                        .as_flattened_mut()
                        .get_mut(dst..dst + TILE_COLOR_ROW_BYTES),
                    plane.get(src..src + TILE_COLOR_ROW_BYTES),
                ) {
                    dst_row.copy_from_slice(src_row);
                }
                cache.loaded_color |= 1u32 << r;
                loaded += 1;
            }
        } else {
            let copy_bytes = cols * 4;
            while missing != 0 {
                let r = missing.trailing_zeros() as usize;
                missing &= missing - 1;
                let dst = r * TILE_STRIDE + col_lo;
                let src = ((tile.y as usize + r) * width + tile.x as usize + col_lo) * 4;
                if let (Some(row), Some(src_row)) = (
                    cache.color.get_mut(dst..dst + cols),
                    plane.get(src..src + copy_bytes),
                ) {
                    row.as_flattened_mut().copy_from_slice(src_row);
                }
                cache.loaded_color |= 1u32 << r;
                loaded += 1;
            }
        }
    } else {
        while missing != 0 {
            let r = missing.trailing_zeros() as usize;
            missing &= missing - 1;
            cache.loaded_color |= 1u32 << r;
            loaded += 1;
        }
    }
    loaded
}

/// Copies `rows` full tile rows from a strided plane into contiguous tile rows,
/// returning early when the source rows do not fit the plane.
#[inline]
fn copy_full_tile_rows<const ROW: usize, T: Copy>(
    dst_rows: &mut [T],
    src: &[T],
    src_base: usize,
    src_stride: usize,
    rows: usize,
) {
    if rows == 0 || src_stride < ROW {
        return;
    }
    let end = (rows - 1)
        .checked_mul(src_stride)
        .and_then(|off| off.checked_add(ROW))
        .and_then(|off| src_base.checked_add(off));
    let Some(src_span) = end.and_then(|end| src.get(src_base..end)) else {
        return;
    };
    for (dst_row, src_chunk) in dst_rows
        .chunks_exact_mut(ROW)
        .zip(src_span.chunks(src_stride))
    {
        if let Some(src_row) = src_chunk.first_chunk::<ROW>() {
            dst_row.copy_from_slice(src_row);
        }
    }
}

/// Loads the active planes of one tile into the L1 cache, row by row.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn load_tile(
    cache: &mut TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
    col_min: i32,
    col_max: i32,
    bin_len: usize,
    persistent: bool,
) {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    let plan = ctx.cache;
    // Clamp the touched rows to the tile; `get` below then skips a row instead of trapping.
    let row_lo = row_min.clamp(0, TILE_SIZE) as usize;
    let row_hi = row_max.clamp(0, TILE_SIZE) as usize;
    let rows_touched = row_hi.saturating_sub(row_lo);
    // Clamp the touched columns to the valid tile width and track full-width coverage.
    let col_lo = col_min.clamp(0, tw as i32) as usize;
    let col_hi = col_max.clamp(col_lo as i32, tw as i32) as usize;
    let full_cols = col_lo == 0 && col_hi == tw;
    cache.loaded_color = 0;
    // An empty row or column span touches no pixels, so skip every plane load.
    if rows_touched == 0 || col_lo >= col_hi {
        return;
    }
    // Only a tile aligned to the 32x32 grid maps to one clean bit; any offset stays a load.
    let grid_aligned = (tile.x & (TILE_SIZE - 1)) == 0 && (tile.y & (TILE_SIZE - 1)) == 0;
    let gx = (tile.x / TILE_SIZE) as usize;
    let gy = (tile.y / TILE_SIZE) as usize;
    if plan.color && !plan.depth_load {
        if grid_aligned && target.is_color0_tile_clean(gx, gy) {
            let value = target.clear_color0_val();
            if full_cols && tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.color.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in row_lo..row_hi {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.color.get_mut(dst + col_lo..dst + col_hi) {
                        row.fill(value);
                    }
                }
            }
        } else if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_ref() {
            if tile.x >= 0 && full_cols && tw == TILE_STRIDE {
                let row_bytes = width * 4;
                let x_byte = tile.x as usize * 4;
                let start = row_lo * TILE_COLOR_ROW_BYTES;
                let end = row_hi * TILE_COLOR_ROW_BYTES;
                let src = (tile.y as usize + row_lo) * row_bytes + x_byte;
                if let Some(dst_rows) = cache.color.as_flattened_mut().get_mut(start..end) {
                    copy_full_tile_rows::<TILE_COLOR_ROW_BYTES, u8>(
                        dst_rows,
                        plane.as_bytes(),
                        src,
                        row_bytes,
                        rows_touched,
                    );
                }
            } else {
                let cols = col_hi - col_lo;
                let copy_bytes = cols * 4;
                let mut src =
                    ((tile.y as usize + row_lo) * width + tile.x as usize) * 4 + col_lo * 4;
                let mut dst = row_lo * TILE_STRIDE + col_lo;
                for _ in row_lo..row_hi {
                    // A valid tile always fits, so the row copy is unchanged; `get` avoids a trap.
                    if let (Some(row), Some(src_row)) = (
                        cache.color.get_mut(dst..dst + cols),
                        plane.get(src..src + copy_bytes),
                    ) {
                        row.as_flattened_mut().copy_from_slice(src_row);
                    }
                    dst += TILE_STRIDE;
                    src += width * 4;
                }
            }
        }
        cache.loaded_color = u32::MAX;
    }
    if plan.depth_load {
        // Hi-Z is only sound while depth can only decrease, i.e. `LESS`/`LEQUAL`.
        let depth_func_ok = matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        );
        let clean_aligned = grid_aligned && target.is_depth_tile_clean(gx, gy);
        // A deferred plane holds stale bytes outside its still-clean tiles, so a tile that
        // will be read or stored first gets its clear value back in the backing plane.
        if target.is_depth_deferred() && (plan.depth_store || !clean_aligned) {
            target.materialize_depth_rect(tile);
        }
        if clean_aligned {
            let value = target.clear_depth_val();
            if full_cols && tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.depth.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in row_lo..row_hi {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.depth.get_mut(dst + col_lo..dst + col_hi) {
                        row.fill(value);
                    }
                }
            }
            // Every scanned row of a clean tile holds `value`, so the bound is exact.
            cache.hiz_max.fill(value);
            cache.hiz_valid = depth_func_ok;
            cache.hiz_full = depth_func_ok;
            cache.depth_clean = true;
        } else if let Some(plane) = target.depth.as_ref() {
            cache.depth_clean = false;
            if tile.x >= 0 && full_cols && tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                let src = (tile.y as usize + row_lo) * width + tile.x as usize;
                if let Some(dst_rows) = cache.depth.get_mut(start..end) {
                    copy_full_tile_rows::<TILE_STRIDE, f32>(
                        dst_rows,
                        plane.as_slice(),
                        src,
                        width,
                        rows_touched,
                    );
                }
            } else {
                let copy_cols = col_hi - col_lo;
                let mut src = (tile.y as usize + row_lo) * width + tile.x as usize + col_lo;
                let mut dst = row_lo * TILE_STRIDE + col_lo;
                for _ in row_lo..row_hi {
                    if let (Some(row), Some(src_row)) = (
                        cache.depth.get_mut(dst..dst + copy_cols),
                        plane.get(src..src + copy_cols),
                    ) {
                        row.copy_from_slice(src_row);
                    }
                    dst += TILE_STRIDE;
                    src += width;
                }
            }
            // A persisted whole-tile bound replaces the 1 KB scan; otherwise only a busy bin
            // pays for it, and only block-aligned rows make the scan whole-tile valid.
            let persisted = if persistent && grid_aligned {
                target.tile_hiz_max(gx, gy)
            } else {
                None
            };
            if let Some(hiz) = persisted {
                cache.hiz_max = hiz;
                cache.hiz_valid = depth_func_ok;
                cache.hiz_full = depth_func_ok;
            } else if depth_func_ok && full_cols && bin_len >= 4 {
                cache.hiz_full = row_lo.is_multiple_of(8) && row_hi.is_multiple_of(8);
                cache.hiz_valid = compute_hiz(cache, row_lo, row_hi);
                cache.hiz_full &= cache.hiz_valid;
            } else {
                cache.hiz_valid = false;
                cache.hiz_full = false;
            }
        }
        #[cfg(test)]
        if cache.corrupt_hiz {
            cache.hiz_max = [0.0; 16];
        }
    }
    if plan.stencil_load {
        let clean_aligned = grid_aligned && target.is_stencil_tile_clean(gx, gy);
        if target.is_stencil_deferred() && (plan.stencil_store || !clean_aligned) {
            target.materialize_stencil_rect(tile);
        }
        if clean_aligned {
            let value = target.clear_stencil_val();
            if full_cols && tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                if let Some(span) = cache.stencil.get_mut(start..end) {
                    span.fill(value);
                }
            } else {
                for r in row_lo..row_hi {
                    let dst = r * TILE_STRIDE;
                    if let Some(row) = cache.stencil.get_mut(dst + col_lo..dst + col_hi) {
                        row.fill(value);
                    }
                }
            }
        } else if let Some(plane) = target.stencil.as_ref() {
            if tile.x >= 0 && full_cols && tw == TILE_STRIDE {
                let start = row_lo * TILE_STRIDE;
                let end = row_hi * TILE_STRIDE;
                let src = (tile.y as usize + row_lo) * width + tile.x as usize;
                if let Some(dst_rows) = cache.stencil.get_mut(start..end) {
                    copy_full_tile_rows::<TILE_STRIDE, u8>(
                        dst_rows,
                        plane.as_slice(),
                        src,
                        width,
                        rows_touched,
                    );
                }
            } else {
                let copy_cols = col_hi - col_lo;
                let mut src = (tile.y as usize + row_lo) * width + tile.x as usize + col_lo;
                let mut dst = row_lo * TILE_STRIDE + col_lo;
                for _ in row_lo..row_hi {
                    if let (Some(row), Some(src_row)) = (
                        cache.stencil.get_mut(dst..dst + copy_cols),
                        plane.get(src..src + copy_cols),
                    ) {
                        row.copy_from_slice(src_row);
                    }
                    dst += TILE_STRIDE;
                    src += width;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};

    const TEST_VS: &str =
        "attribute vec2 a_pos;\nvoid main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    const TEST_FS: &str = "precision highp float;\nvoid main() { gl_FragColor = vec4(1.0); }";

    fn test_program() -> CompiledProgram {
        compile_and_link(TEST_VS, TEST_FS, GlApi::WebGl1, &[]).expect("test program links")
    }

    fn test_state(width: u32, height: u32) -> DrawState {
        let mut state = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: width as i32,
                h: height as i32,
            },
            ..DrawState::default()
        };
        state.depth.func = CompareFunc::Less;
        state.depth.test_enabled = true;
        state.depth.write_mask = true;
        state
    }

    fn make_ctx<'a>(
        program: &'a CompiledProgram,
        state: &'a DrawState,
        samplers: &'a NullSampler,
        width: u32,
        height: u32,
        cache: CachePlan,
    ) -> DrawCtx<'a> {
        DrawCtx {
            program,
            fs_uniforms: &[],
            samplers,
            state,
            clip: Rect {
                x: 0,
                y: 0,
                w: width as i32,
                h: height as i32,
            },
            height: height as f32,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: true,
            has_stencil: true,
            cache,
            builtin_mask: 0,
            needs_depth: false,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        }
    }

    fn sentinel_cache() -> TileCache {
        let mut cache = TileCache::default();
        cache.color.fill([0xEE; 4]);
        cache.depth.fill(-7.0);
        cache.stencil.fill(0xCC);
        cache
    }

    fn dirty_target(width: u32, height: u32) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, true, true).expect("target");
        let rect = Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], Some(rect));
        target.clear_depth(0.5, true, Some(rect));
        target.clear_stencil(0x11, 0xff, Some(rect));
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            for (i, byte) in px.bytes.iter_mut().enumerate() {
                *byte = (i as u8).wrapping_mul(7).wrapping_add(3);
            }
        }
        if let Some(depth) = target.depth.as_mut() {
            for (i, value) in depth.iter_mut().enumerate() {
                *value = ((i % 97) as f32) / 97.0;
            }
        }
        if let Some(stencil) = target.stencil.as_mut() {
            for (i, value) in stencil.iter_mut().enumerate() {
                *value = (i as u8).wrapping_mul(13).wrapping_add(5);
            }
        }
        target
    }

    fn check_color_rows(
        cache: &TileCache,
        plane: &[u8],
        width: usize,
        tile: Rect,
        row_min: usize,
        row_max: usize,
        tw: usize,
    ) {
        for r in 0..TILE_STRIDE {
            let dst = r * TILE_STRIDE;
            if r >= row_min && r < row_max {
                let src = ((tile.y as usize + r) * width + tile.x as usize) * 4;
                for c in 0..tw {
                    assert_eq!(
                        cache.color[dst + c],
                        [
                            plane[src + c * 4],
                            plane[src + c * 4 + 1],
                            plane[src + c * 4 + 2],
                            plane[src + c * 4 + 3],
                        ],
                        "color mismatch tile={tile:?} row={r} col={c}"
                    );
                }
                for c in tw..TILE_STRIDE {
                    assert_eq!(cache.color[dst + c], [0xEE; 4]);
                }
            } else {
                for c in 0..TILE_STRIDE {
                    assert_eq!(cache.color[dst + c], [0xEE; 4]);
                }
            }
        }
    }

    #[test]
    fn load_color_rows_matches_plane_and_clear_for_full_and_partial_tiles() {
        let (width, height) = (67u32, 65u32);
        let target = dirty_target(width, height);
        let plane = match target.colors[0].as_ref() {
            Some(ColorPlane::Rgba8(px)) => px.bytes.clone(),
            _ => panic!("missing rgba8 plane"),
        };
        let tiles = [
            Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            Rect {
                x: 32,
                y: 0,
                w: 32,
                h: 32,
            },
            Rect {
                x: 64,
                y: 32,
                w: 32,
                h: 32,
            },
            Rect {
                x: 3,
                y: 7,
                w: 32,
                h: 32,
            },
            Rect {
                x: 32,
                y: 16,
                w: 32,
                h: 32,
            },
        ];
        let masks = [u32::MAX, 0b101, (1u32 << 5) | (1 << 31), 1u32 << 17];
        for tile in tiles {
            let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for mask in masks {
                let mut cache = sentinel_cache();
                let got = load_color_rows(&mut cache, &target, tile, mask);
                assert_eq!(got, mask.count_ones() as usize);
                assert_eq!(cache.loaded_color, mask);
                for r in 0..TILE_SIZE as usize {
                    let dst = r * TILE_STRIDE;
                    if mask & (1u32 << r) != 0 {
                        let src = ((tile.y as usize + r) * width as usize + tile.x as usize) * 4;
                        for c in 0..tw {
                            assert_eq!(
                                cache.color[dst + c],
                                [
                                    plane[src + c * 4],
                                    plane[src + c * 4 + 1],
                                    plane[src + c * 4 + 2],
                                    plane[src + c * 4 + 3],
                                ],
                                "tile={tile:?} row={r} col={c}"
                            );
                        }
                        for c in tw..TILE_STRIDE {
                            assert_eq!(cache.color[dst + c], [0xEE; 4]);
                        }
                    } else {
                        for c in 0..TILE_STRIDE {
                            assert_eq!(cache.color[dst + c], [0xEE; 4]);
                        }
                    }
                }
            }
        }
        let mut clean = RenderTarget::new(width, height, true, true).expect("target");
        clean.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        let clear = clean.clear_color0_val();
        for tile in [
            Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            Rect {
                x: 32,
                y: 32,
                w: 32,
                h: 32,
            },
            Rect {
                x: 64,
                y: 32,
                w: 32,
                h: 32,
            },
        ] {
            let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            let mask = (1u32 << 0) | (1u32 << 2) | (1u32 << 4) | (1u32 << 31);
            let mut cache = sentinel_cache();
            let got = load_color_rows(&mut cache, &clean, tile, mask);
            assert_eq!(got, mask.count_ones() as usize);
            assert_eq!(cache.loaded_color, mask);
            for r in 0..TILE_SIZE as usize {
                let dst = r * TILE_STRIDE;
                for c in 0..TILE_STRIDE {
                    let want = if mask & (1u32 << r) != 0 && c < tw {
                        clear
                    } else {
                        [0xEE; 4]
                    };
                    assert_eq!(
                        cache.color[dst + c],
                        want,
                        "clean tile={tile:?} row={r} col={c}"
                    );
                }
            }
        }
    }

    #[test]
    fn load_tile_loads_color_rows_for_full_width_and_partial_tiles() {
        let program = test_program();
        let samplers = NullSampler;
        let plan = CachePlan {
            color: true,
            depth_load: false,
            depth_store: false,
            stencil_load: false,
            stencil_store: false,
        };
        for (width, height, tiles) in [
            (
                96u32,
                64u32,
                &[
                    Rect {
                        x: 0,
                        y: 0,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 32,
                        y: 32,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 64,
                        y: 0,
                        w: 32,
                        h: 32,
                    },
                ][..],
            ),
            (
                67u32,
                65u32,
                &[
                    Rect {
                        x: 64,
                        y: 32,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 3,
                        y: 7,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 32,
                        y: 16,
                        w: 32,
                        h: 32,
                    },
                ][..],
            ),
        ] {
            let target = dirty_target(width, height);
            let plane = match target.colors[0].as_ref() {
                Some(ColorPlane::Rgba8(px)) => px.bytes.clone(),
                _ => panic!("missing rgba8 plane"),
            };
            let state = test_state(width, height);
            let ctx = make_ctx(&program, &state, &samplers, width, height, plan);
            for tile in tiles {
                let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
                for (row_min, row_max) in [(0i32, 32i32), (3, 20), (17, 32)] {
                    let mut target = target.clone();
                    let mut cache = sentinel_cache();
                    load_tile(
                        &mut cache,
                        &mut target,
                        *tile,
                        &ctx,
                        row_min,
                        row_max,
                        0,
                        TILE_SIZE,
                        4,
                        false,
                    );
                    assert_eq!(cache.loaded_color, u32::MAX);
                    check_color_rows(
                        &cache,
                        &plane,
                        width as usize,
                        *tile,
                        row_min as usize,
                        row_max as usize,
                        tw,
                    );
                    assert!(cache.depth.iter().all(|d| *d == -7.0));
                    assert!(cache.stencil.iter().all(|s| *s == 0xCC));
                }
            }
        }
        let mut clean = RenderTarget::new(67, 65, true, true).expect("target");
        clean.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        let clear = clean.clear_color0_val();
        let state = test_state(67, 65);
        let ctx = make_ctx(&program, &state, &samplers, 67, 65, plan);
        for tile in [
            Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            Rect {
                x: 64,
                y: 32,
                w: 32,
                h: 32,
            },
        ] {
            let tw = (67i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for (row_min, row_max) in [(0i32, 32i32), (3, 20)] {
                let mut cache = sentinel_cache();
                load_tile(
                    &mut cache, &mut clean, tile, &ctx, row_min, row_max, 0, TILE_SIZE, 4, false,
                );
                assert_eq!(cache.loaded_color, u32::MAX);
                for r in 0..TILE_STRIDE {
                    let dst = r * TILE_STRIDE;
                    for c in 0..TILE_STRIDE {
                        let want = if r >= row_min as usize && r < row_max as usize && c < tw {
                            clear
                        } else {
                            [0xEE; 4]
                        };
                        assert_eq!(cache.color[dst + c], want, "tile={tile:?} r={r} c={c}");
                    }
                }
            }
        }
    }

    #[test]
    fn load_tile_loads_depth_and_stencil_rows_for_full_width_and_partial_tiles() {
        let program = test_program();
        let samplers = NullSampler;
        let plan = CachePlan {
            color: false,
            depth_load: true,
            depth_store: false,
            stencil_load: true,
            stencil_store: false,
        };
        for (width, height, tiles) in [
            (
                96u32,
                64u32,
                &[
                    Rect {
                        x: 0,
                        y: 0,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 32,
                        y: 32,
                        w: 32,
                        h: 32,
                    },
                ][..],
            ),
            (
                67u32,
                65u32,
                &[
                    Rect {
                        x: 64,
                        y: 32,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 3,
                        y: 7,
                        w: 32,
                        h: 32,
                    },
                    Rect {
                        x: 32,
                        y: 16,
                        w: 32,
                        h: 32,
                    },
                ][..],
            ),
        ] {
            let target = dirty_target(width, height);
            let depth = target.depth.clone().expect("depth");
            let stencil = target.stencil.clone().expect("stencil");
            let state = test_state(width, height);
            let ctx = make_ctx(&program, &state, &samplers, width, height, plan);
            for tile in tiles {
                let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
                for (row_min, row_max) in [(0i32, 32i32), (3, 20)] {
                    let mut target = target.clone();
                    let mut cache = sentinel_cache();
                    load_tile(
                        &mut cache,
                        &mut target,
                        *tile,
                        &ctx,
                        row_min,
                        row_max,
                        0,
                        TILE_SIZE,
                        4,
                        false,
                    );
                    assert_eq!(cache.loaded_color, 0);
                    assert!(cache.color.iter().all(|px| *px == [0xEE; 4]));
                    assert!(!cache.depth_clean);
                    assert!(cache.hiz_valid);
                    assert_eq!(
                        cache.hiz_full,
                        row_min % 8 == 0 && row_max % 8 == 0,
                        "tile={tile:?} rows={row_min}..{row_max}"
                    );
                    for r in 0..TILE_STRIDE {
                        let dst = r * TILE_STRIDE;
                        if r >= row_min as usize && r < row_max as usize {
                            let src = (tile.y as usize + r) * width as usize + tile.x as usize;
                            for c in 0..tw {
                                assert_eq!(
                                    cache.depth[dst + c].to_bits(),
                                    depth[src + c].to_bits(),
                                    "depth tile={tile:?} r={r} c={c}"
                                );
                                assert_eq!(
                                    cache.stencil[dst + c],
                                    stencil[src + c],
                                    "stencil tile={tile:?} r={r} c={c}"
                                );
                            }
                            for c in tw..TILE_STRIDE {
                                assert_eq!(cache.depth[dst + c].to_bits(), (-7.0f32).to_bits());
                                assert_eq!(cache.stencil[dst + c], 0xCC);
                            }
                        } else {
                            for c in 0..TILE_STRIDE {
                                assert_eq!(cache.depth[dst + c].to_bits(), (-7.0f32).to_bits());
                                assert_eq!(cache.stencil[dst + c], 0xCC);
                            }
                        }
                    }
                }
            }
        }
        let mut clean = RenderTarget::new(67, 65, true, true).expect("target");
        clean.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        clean.clear_depth(0.75, true, None);
        clean.clear_stencil(7, 0xff, None);
        let state = test_state(67, 65);
        let ctx = make_ctx(&program, &state, &samplers, 67, 65, plan);
        for tile in [
            Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            Rect {
                x: 64,
                y: 32,
                w: 32,
                h: 32,
            },
        ] {
            let tw = (67i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for (row_min, row_max) in [(0i32, 32i32), (3, 20)] {
                let mut cache = sentinel_cache();
                load_tile(
                    &mut cache, &mut clean, tile, &ctx, row_min, row_max, 0, TILE_SIZE, 4, false,
                );
                assert!(cache.depth_clean);
                assert!(cache.hiz_valid);
                assert!(cache.hiz_full);
                assert!(cache
                    .hiz_max
                    .iter()
                    .all(|h| h.to_bits() == 0.75f32.to_bits()));
                for r in 0..TILE_STRIDE {
                    let dst = r * TILE_STRIDE;
                    for c in 0..TILE_STRIDE {
                        let want_depth = if r >= row_min as usize && r < row_max as usize && c < tw
                        {
                            0.75f32
                        } else {
                            -7.0
                        };
                        let want_stencil =
                            if r >= row_min as usize && r < row_max as usize && c < tw {
                                7
                            } else {
                                0xCC
                            };
                        assert_eq!(
                            cache.depth[dst + c].to_bits(),
                            want_depth.to_bits(),
                            "clean depth tile={tile:?} r={r} c={c}"
                        );
                        assert_eq!(
                            cache.stencil[dst + c],
                            want_stencil,
                            "clean stencil tile={tile:?} r={r} c={c}"
                        );
                    }
                }
            }
        }
        let mut target = dirty_target(96, 64);
        let state = test_state(96, 64);
        let deferred_plan = CachePlan {
            color: true,
            depth_load: true,
            depth_store: false,
            stencil_load: false,
            stencil_store: false,
        };
        let ctx = make_ctx(&program, &state, &samplers, 96, 64, deferred_plan);
        let mut cache = sentinel_cache();
        load_tile(
            &mut cache,
            &mut target,
            Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            &ctx,
            0,
            32,
            0,
            TILE_SIZE,
            4,
            false,
        );
        assert_eq!(cache.loaded_color, 0);
        assert!(cache.color.iter().all(|px| *px == [0xEE; 4]));
        assert!(!cache.depth_clean);
    }

    #[test]
    fn load_tile_skips_plane_io_when_no_pixels_are_touched() {
        let program = test_program();
        let samplers = NullSampler;
        let plan = CachePlan {
            color: true,
            depth_load: true,
            depth_store: false,
            stencil_load: true,
            stencil_store: false,
        };
        let mut target = dirty_target(64, 64);
        let state = test_state(64, 64);
        let ctx = make_ctx(&program, &state, &samplers, 64, 64, plan);
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let spans = [(8i32, 8i32, 0, TILE_SIZE), (0, 32, 5, 5)];
        for (row_min, row_max, col_min, col_max) in spans {
            let mut cache = sentinel_cache();
            cache.loaded_color = u32::MAX;
            load_tile(
                &mut cache,
                &mut target,
                tile,
                &ctx,
                row_min,
                row_max,
                col_min,
                col_max,
                4,
                false,
            );
            assert_eq!(cache.loaded_color, 0);
            assert!(cache.color.iter().all(|px| *px == [0xEE; 4]));
            assert!(cache.depth.iter().all(|d| *d == -7.0));
            assert!(cache.stencil.iter().all(|s| *s == 0xCC));
        }
    }
}
