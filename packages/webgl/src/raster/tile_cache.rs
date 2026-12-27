// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use core::ops::Range;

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

/// Row layout of one cached 32x32 tile plane against its target plane.
#[derive(Clone, Copy)]
pub(super) struct RowGeom {
    cache_stride: usize,
    plane_stride: usize,
    plane_x: usize,
    copy: usize,
}

impl RowGeom {
    /// Element offset of tile-local row `r` inside the cached tile.
    #[inline(always)]
    fn cache_off(self, r: usize) -> usize {
        r * self.cache_stride
    }

    /// Element offset of tile-local row `r` inside the target plane, when it addresses.
    #[inline(always)]
    fn plane_off(self, tile_y: usize, r: usize) -> Option<usize> {
        let row = tile_y.checked_add(r)?;
        row.checked_mul(self.plane_stride)?
            .checked_add(self.plane_x)
    }
}

/// Clamped pixel width of `tile` in `target`, the target row width, and the 32x32 grid
/// cell when the tile is grid aligned and inside the target.
pub(super) fn tile_geometry(
    target: &RenderTarget,
    tile: Rect,
) -> (usize, usize, Option<(usize, usize)>) {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let aligned = tile.x >= 0
        && tile.y >= 0
        && (tile.x & (TILE_SIZE - 1)) == 0
        && (tile.y & (TILE_SIZE - 1)) == 0;
    let cell = if aligned {
        Some(((tile.x / TILE_SIZE) as usize, (tile.y / TILE_SIZE) as usize))
    } else {
        None
    };
    (tw, target.width as usize, cell)
}

/// Element column of the tile's left edge in a target plane row; a tile left of the
/// plane gets `usize::MAX` so every row lookup misses instead of wrapping.
#[inline(always)]
fn plane_x(tile_x: i32, per_px: usize) -> usize {
    if tile_x < 0 {
        return usize::MAX;
    }
    (tile_x as usize).saturating_mul(per_px)
}

/// Byte layout of the cached RGBA8 tile rows against the target's color0 plane.
#[inline(always)]
pub(super) fn color_geom(tile: Rect, width: usize, tw: usize) -> RowGeom {
    RowGeom {
        cache_stride: TILE_COLOR_ROW_BYTES,
        plane_stride: width * 4,
        plane_x: plane_x(tile.x, 4),
        copy: tw * 4,
    }
}

/// Element layout of the cached depth or stencil tile rows against the target plane.
#[inline(always)]
pub(super) fn scalar_geom(tile: Rect, width: usize, tw: usize) -> RowGeom {
    RowGeom {
        cache_stride: TILE_STRIDE,
        plane_stride: width,
        plane_x: plane_x(tile.x, 1),
        copy: tw,
    }
}

/// Fills one cached row `r` with `value`; a row outside the cache is skipped.
#[inline(always)]
pub(super) fn fill_row<T: Copy>(dst: &mut [T], geom: RowGeom, r: usize, value: T) {
    let d = geom.cache_off(r);
    if let Some(row) = dst.get_mut(d..d + geom.copy) {
        row.fill(value);
    }
}

/// Fills the tile-local `rows` of one cached plane, in one span when rows are full width.
pub(super) fn fill_rows<T: Copy>(dst: &mut [T], geom: RowGeom, rows: Range<usize>, value: T) {
    if geom.copy == geom.cache_stride {
        let start = rows.start * geom.cache_stride;
        let end = rows.end * geom.cache_stride;
        if let Some(span) = dst.get_mut(start..end) {
            span.fill(value);
            return;
        }
    }
    for r in rows {
        fill_row(dst, geom, r, value);
    }
}

/// Copies one cached row `r` from the target plane; a missing row or source is skipped.
#[inline(always)]
pub(super) fn copy_row<T: Copy>(dst: &mut [T], src: &[T], geom: RowGeom, tile_y: usize, r: usize) {
    let d = geom.cache_off(r);
    let Some(s) = geom.plane_off(tile_y, r) else {
        return;
    };
    let (Some(row), Some(src_row)) = (dst.get_mut(d..d + geom.copy), src.get(s..s + geom.copy))
    else {
        return;
    };
    row.copy_from_slice(src_row);
}

/// Copies the tile-local `rows` of one cached plane from the target plane.
pub(super) fn copy_rows<T: Copy>(
    dst: &mut [T],
    src: &[T],
    geom: RowGeom,
    tile_y: usize,
    rows: Range<usize>,
) {
    for r in rows {
        copy_row(dst, src, geom, tile_y, r);
    }
}

/// Copies the cached rows in `bits` into the target plane, returning the rows stored.
pub(super) fn store_rows<T: Copy>(
    src: &[T],
    dst: &mut [T],
    geom: RowGeom,
    tile_y: usize,
    mut bits: u32,
) -> usize {
    let mut stored = 0usize;
    while bits != 0 {
        let r = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let s = geom.cache_off(r);
        let Some(d) = geom.plane_off(tile_y, r) else {
            continue;
        };
        let (Some(row), Some(dst_row)) = (src.get(s..s + geom.copy), dst.get_mut(d..d + geom.copy))
        else {
            continue;
        };
        dst_row.copy_from_slice(row);
        stored += 1;
    }
    stored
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

/// Writes one packed RGBA8 pixel through a precomputed keep byte mask.
#[inline(always)]
fn write_packed_px(px: &mut [u8; 4], word: u32, keep: u32) {
    let dst = u32::from_le_bytes(*px);
    *px = ((dst & keep) | (word & !keep)).to_le_bytes();
}

/// Branchless masked write of one RGBA8 pixel into the tile cache.
#[inline(always)]
pub(super) fn cache_write_rgba(cache: &mut TileCache, idx: usize, rgba: [f32; 4], mask: [bool; 4]) {
    cache.mark_color(idx);
    let keep = color_mask_keep(mask);
    let px = &mut cache.color[idx & TILE_MASK];
    write_packed_px(px, u32::from_le_bytes(pack_u8x4(rgba)), keep);
}

/// Writes one pre-packed RGBA8 pixel through a precomputed byte mask into the tile cache.
#[inline(always)]
pub(super) fn cache_write_packed_masked(cache: &mut TileCache, idx: usize, word: u32, keep: u32) {
    let px = &mut cache.color[idx & TILE_MASK];
    write_packed_px(px, word, keep);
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
        let mut dm = pass;
        while dm != 0 {
            let li = dm.trailing_zeros() as usize;
            dm &= dm - 1;
            if let Some(slot) = depth_buf.get_mut(idxs[li & 3]) {
                *slot = zf[li & 3];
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
    // A full mask keeps no channel, so both branches write the whole pixel word.
    let keep = if full_mask { 0 } else { keep };
    let mut cm = pass;
    while cm != 0 {
        let li = cm.trailing_zeros() as usize;
        cm &= cm - 1;
        write_rgba8_px_masked(bytes, idxs[li & 3], w[li & 3].to_le_bytes(), keep);
    }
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
    flush_frag_depth_target_quad_general::<false>,
    flush_frag_depth_target_quad_general::<true>,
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
    let packed = force_alpha_packed(pack_u8x4_scalar(r, g, b, a), ctx.force_opaque_alpha);
    write_pixel_cache_fast(
        ctx,
        cache,
        idx,
        depth,
        front,
        [r, g, b, a],
        packed,
        color_count,
    );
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
        cache_blend_pixel(ctx, cache, idx, color[0], color[1], color[2], color[3]);
    }
}

/// Loads the requested tile-local color rows from the clean clear value or color plane.
pub(super) fn load_color_rows(
    cache: &mut TileCache,
    target: &RenderTarget,
    tile: Rect,
    mut missing: u32,
) -> usize {
    let (tw, width, cell) = tile_geometry(target, tile);
    let geom = color_geom(tile, width, tw);
    let tile_y = usize::try_from(tile.y).unwrap_or(usize::MAX);
    // Only a tile aligned to the 32x32 grid maps to one clean bit; any offset stays a load.
    let clean = cell.is_some_and(|(gx, gy)| target.is_color0_tile_clean(gx, gy));
    let clear = if clean {
        target.clear_color0_val()
    } else {
        [0; 4]
    };
    let plane = match target.colors[0].as_ref() {
        Some(ColorPlane::Rgba8(plane)) if !clean => Some(plane.as_bytes()),
        _ => None,
    };
    let mut loaded = 0usize;
    while missing != 0 {
        let r = missing.trailing_zeros() as usize;
        missing &= missing - 1;
        match plane {
            Some(src) => copy_row(cache.color.as_flattened_mut(), src, geom, tile_y, r),
            None if clean => {
                let px = scalar_geom(tile, width, tw);
                fill_row(cache.color.as_mut_slice(), px, r, clear)
            }
            None => {}
        }
        cache.loaded_color |= 1u32 << r;
        loaded += 1;
    }
    loaded
}

/// Loads the active planes of one tile into the L1 cache, row by row.
#[allow(clippy::too_many_arguments)]
pub(super) fn load_tile(
    cache: &mut TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
    bin_len: usize,
    persistent: bool,
) {
    let (tw, width, cell) = tile_geometry(target, tile);
    let plan = ctx.cache;
    let tile_y = usize::try_from(tile.y).unwrap_or(usize::MAX);
    // Clamp the touched rows to the tile; `get` below then skips a row instead of trapping.
    let row_lo = row_min.clamp(0, TILE_SIZE) as usize;
    let row_hi = row_max.clamp(0, TILE_SIZE) as usize;
    let rows = row_lo..row_hi;
    cache.loaded_color = 0;
    if plan.color && !plan.depth_load {
        let clean = cell.is_some_and(|(gx, gy)| target.is_color0_tile_clean(gx, gy));
        if clean {
            let clear = target.clear_color0_val();
            let px = scalar_geom(tile, width, tw);
            fill_rows(cache.color.as_mut_slice(), px, rows.clone(), clear);
        } else if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_ref() {
            let geom = color_geom(tile, width, tw);
            let src = plane.as_bytes();
            copy_rows(
                cache.color.as_flattened_mut(),
                src,
                geom,
                tile_y,
                rows.clone(),
            );
        }
        cache.loaded_color = u32::MAX;
    }
    if plan.depth_load {
        // Hi-Z is only sound while depth can only decrease, i.e. `LESS`/`LEQUAL`.
        let depth_func_ok = matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        );
        let clean = cell.is_some_and(|(gx, gy)| target.is_depth_tile_clean(gx, gy));
        // A deferred plane holds stale bytes outside its still-clean tiles, so a tile that
        // will be read or stored first gets its clear value back in the backing plane.
        if target.is_depth_deferred() && (plan.depth_store || !clean) {
            target.materialize_depth_rect(tile);
        }
        let geom = scalar_geom(tile, width, tw);
        if clean {
            let value = target.clear_depth_val();
            fill_rows(&mut cache.depth, geom, rows.clone(), value);
            // Every scanned row of a clean tile holds `value`, so the bound is exact.
            cache.hiz_max.fill(value);
            cache.hiz_valid = depth_func_ok;
            cache.hiz_full = depth_func_ok;
            cache.depth_clean = true;
        } else if let Some(plane) = target.depth.as_deref().map(Vec::as_slice) {
            cache.depth_clean = false;
            copy_rows(&mut cache.depth, plane, geom, tile_y, rows.clone());
            // A persisted whole-tile bound replaces the 1 KB scan; otherwise only a busy bin
            // pays for it, and only block-aligned rows make the scan whole-tile valid.
            let persisted = if persistent {
                cell.and_then(|(gx, gy)| target.tile_hiz_max(gx, gy))
            } else {
                None
            };
            if let Some(hiz) = persisted {
                cache.hiz_max = hiz;
                cache.hiz_valid = depth_func_ok;
                cache.hiz_full = depth_func_ok;
            } else if depth_func_ok && bin_len >= 4 {
                cache.hiz_full = row_lo % 8 == 0 && row_hi % 8 == 0;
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
        let clean = cell.is_some_and(|(gx, gy)| target.is_stencil_tile_clean(gx, gy));
        if target.is_stencil_deferred() && (plan.stencil_store || !clean) {
            target.materialize_stencil_rect(tile);
        }
        let geom = scalar_geom(tile, width, tw);
        if clean {
            let value = target.clear_stencil_val();
            fill_rows(&mut cache.stencil, geom, rows, value);
        } else if let Some(plane) = target.stencil.as_deref() {
            copy_rows(&mut cache.stencil, plane, geom, tile_y, rows);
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
        if let Some(depth) = crate::target::depth_plane_mut(&mut target.depth) {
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

    /// Tile-aligned 32x32 rect at `(x, y)`.
    const fn tile(x: i32, y: i32) -> Rect {
        Rect {
            x,
            y,
            w: TILE_SIZE,
            h: TILE_SIZE,
        }
    }

    /// Tiles of a 67x65 target: a clipped edge, an off-grid origin, and a half-width row.
    const PARTIAL_TILES: [Rect; 3] = [tile(64, 32), tile(3, 7), tile(32, 16)];

    /// Bit-per-row mask of the tile-local rows `[lo, hi)`.
    fn row_bits(lo: usize, hi: usize) -> u32 {
        (((1u64 << hi) - (1u64 << lo)) & 0xFFFF_FFFF) as u32
    }

    /// Cached color pixels of `tile`: loaded rows inside `tw` hold `want`, the rest the
    /// `0xEE` sentinel.
    fn check_color_px(
        cache: &TileCache,
        tile: Rect,
        tw: usize,
        mask: u32,
        want: impl Fn(usize, usize) -> [u8; 4],
    ) {
        for r in 0..TILE_STRIDE {
            let dst = r * TILE_STRIDE;
            let loaded = mask & (1u32 << r) != 0;
            for c in 0..TILE_STRIDE {
                let expect = if loaded && c < tw {
                    want(r, c)
                } else {
                    [0xEE; 4]
                };
                assert_eq!(cache.color[dst + c], expect, "tile={tile:?} r={r} c={c}");
            }
        }
    }

    /// Cached depth and stencil pixels of `tile`: loaded rows inside `tw` hold `want`, the
    /// rest the `-7.0` / `0xCC` sentinels.
    fn check_depth_stencil_px(
        cache: &TileCache,
        tile: Rect,
        tw: usize,
        mask: u32,
        want: impl Fn(usize, usize) -> (f32, u8),
    ) {
        for r in 0..TILE_STRIDE {
            let dst = r * TILE_STRIDE;
            let loaded = mask & (1u32 << r) != 0;
            for c in 0..TILE_STRIDE {
                let (depth, stencil) = if loaded && c < tw {
                    want(r, c)
                } else {
                    (-7.0, 0xCC)
                };
                assert_eq!(
                    cache.depth[dst + c].to_bits(),
                    depth.to_bits(),
                    "depth tile={tile:?} r={r} c={c}"
                );
                assert_eq!(
                    cache.stencil[dst + c],
                    stencil,
                    "stencil {tile:?} r={r} c={c}"
                );
            }
        }
    }

    /// RGBA8 pixel of the color plane at tile-local `(r, c)`.
    fn plane_px(plane: &[u8], width: usize, tile: Rect, r: usize, c: usize) -> [u8; 4] {
        let at = ((tile.y as usize + r) * width + tile.x as usize + c) * 4;
        [plane[at], plane[at + 1], plane[at + 2], plane[at + 3]]
    }

    /// Depth and stencil plane values at tile-local `(r, c)`.
    fn plane_z_s(
        depth: &[f32],
        stencil: &[u8],
        width: usize,
        tile: Rect,
        r: usize,
        c: usize,
    ) -> (f32, u8) {
        let at = (tile.y as usize + r) * width + tile.x as usize + c;
        (depth[at], stencil[at])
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
            tile(0, 0),
            tile(32, 0),
            tile(64, 32),
            tile(3, 7),
            tile(32, 16),
        ];
        let masks = [u32::MAX, 0b101, (1u32 << 5) | (1 << 31), 1u32 << 17];
        for tile in tiles {
            let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for mask in masks {
                let mut cache = sentinel_cache();
                let got = load_color_rows(&mut cache, &target, tile, mask);
                assert_eq!(got, mask.count_ones() as usize);
                assert_eq!(cache.loaded_color, mask);
                let want = |r, c| plane_px(plane.as_slice(), width as usize, tile, r, c);
                check_color_px(&cache, tile, tw, mask, want);
            }
        }
        let mut clean = RenderTarget::new(width, height, true, true).expect("target");
        clean.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        let clear = clean.clear_color0_val();
        let mask = (1u32 << 0) | (1u32 << 2) | (1u32 << 4) | (1u32 << 31);
        for tile in [tile(0, 0), tile(32, 32), tile(64, 32)] {
            let tw = (width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            let mut cache = sentinel_cache();
            let got = load_color_rows(&mut cache, &clean, tile, mask);
            assert_eq!(got, mask.count_ones() as usize);
            assert_eq!(cache.loaded_color, mask);
            check_color_px(&cache, tile, tw, mask, |_, _| clear);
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
            (96u32, 64u32, &[tile(0, 0), tile(32, 32), tile(64, 0)][..]),
            (67u32, 65u32, &PARTIAL_TILES[..]),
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
                        4,
                        false,
                    );
                    assert_eq!(cache.loaded_color, u32::MAX);
                    let mask = row_bits(row_min as usize, row_max as usize);
                    let want = |r, c| plane_px(plane.as_slice(), width as usize, *tile, r, c);
                    check_color_px(&cache, *tile, tw, mask, want);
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
        for tile in [tile(0, 0), tile(64, 32)] {
            let tw = (67i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for (row_min, row_max) in [(0i32, 32i32), (3, 20)] {
                let mut cache = sentinel_cache();
                load_tile(
                    &mut cache, &mut clean, tile, &ctx, row_min, row_max, 4, false,
                );
                assert_eq!(cache.loaded_color, u32::MAX);
                let mask = row_bits(row_min as usize, row_max as usize);
                check_color_px(&cache, tile, tw, mask, |_, _| clear);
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
            (96u32, 64u32, &[tile(0, 0), tile(32, 32)][..]),
            (67u32, 65u32, &PARTIAL_TILES[..]),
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
                    let mask = row_bits(row_min as usize, row_max as usize);
                    let want = |r, c| plane_z_s(&depth, &stencil, width as usize, *tile, r, c);
                    check_depth_stencil_px(&cache, *tile, tw, mask, want);
                }
            }
        }
        let mut clean = RenderTarget::new(67, 65, true, true).expect("target");
        clean.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        clean.clear_depth(0.75, true, None);
        clean.clear_stencil(7, 0xff, None);
        let state = test_state(67, 65);
        let ctx = make_ctx(&program, &state, &samplers, 67, 65, plan);
        for tile in [tile(0, 0), tile(64, 32)] {
            let tw = (67i32 - tile.x).clamp(0, TILE_SIZE) as usize;
            for (row_min, row_max) in [(0i32, 32i32), (3, 20)] {
                let mut cache = sentinel_cache();
                load_tile(
                    &mut cache, &mut clean, tile, &ctx, row_min, row_max, 4, false,
                );
                assert!(cache.depth_clean);
                assert!(cache.hiz_valid);
                assert!(cache.hiz_full);
                assert!(cache
                    .hiz_max
                    .iter()
                    .all(|h| h.to_bits() == 0.75f32.to_bits()));
                let mask = row_bits(row_min as usize, row_max as usize);
                check_depth_stencil_px(&cache, tile, tw, mask, |_, _| (0.75f32, 7));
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
        load_tile(&mut cache, &mut target, tile(0, 0), &ctx, 0, 32, 4, false);
        assert_eq!(cache.loaded_color, 0);
        assert!(cache.color.iter().all(|px| *px == [0xEE; 4]));
        assert!(!cache.depth_clean);
    }
}
