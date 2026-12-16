// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Runtime-indexed cold flush dispatch: `wasm-opt -O3` inlines every single-caller
/// `#[inline(never)]` helper into `Raster::flush`, so the cold VRS, depth-only,
/// `gl_FragDepth`, and MRT flushes are reached through one table call instead.
pub(super) type ColdFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32, u32, bool);

/// Runtime-indexed hot flush dispatch so `flush` stays small while each commit loop keeps
/// its own frame and register allocation.
pub(super) type HotFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32, u32, bool);

pub(super) fn hot_flush_opaque(r: &mut Raster<'_>, write_mask: u32, _early: u32, _front: bool) {
    r.flush_opaque(write_mask);
}
pub(super) fn hot_flush_blend(r: &mut Raster<'_>, write_mask: u32, _early: u32, _front: bool) {
    r.flush_alpha_blend_cached(write_mask);
}
pub(super) fn hot_flush_discard(r: &mut Raster<'_>, alive_bits: u32, _early: u32, _front: bool) {
    r.flush_discard_cached(alive_bits);
}
pub(super) fn hot_flush_single(r: &mut Raster<'_>, alive_bits: u32, early: u32, front: bool) {
    r.flush_single(alive_bits, early, front);
}

/// Runtime-indexed cached blend flush: fixed-point family codes `0..=5`, or `6` for the
/// generic float/canvas loop.
pub(super) type BlendCachedFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32);

pub(super) fn blend_cached_flush_fixed_0(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA>(mask);
}
pub(super) fn blend_cached_flush_fixed_1(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_ALPHA>(mask);
}
pub(super) fn blend_cached_flush_fixed_2(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_PREMULT>(mask);
}
pub(super) fn blend_cached_flush_fixed_3(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE>(mask);
}
pub(super) fn blend_cached_flush_fixed_4(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(mask);
}
pub(super) fn blend_cached_flush_fixed_5(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<true, FIXED_SRC_ALPHA_ONE_KEEP>(mask);
}
pub(super) fn blend_cached_flush_generic(r: &mut Raster<'_>, mask: u32) {
    r.flush_alpha_blend_cached_impl::<false, 0>(mask);
}

pub(super) const BLEND_CACHED_FLUSH: [BlendCachedFlushFn; 7] = [
    blend_cached_flush_fixed_0,
    blend_cached_flush_fixed_1,
    blend_cached_flush_fixed_2,
    blend_cached_flush_fixed_3,
    blend_cached_flush_fixed_4,
    blend_cached_flush_fixed_5,
    blend_cached_flush_generic,
];

/// `(code << 1) | lequal`: `0` = opaque, `1` = fast blend, `2` = discard cached,
/// `3` = single. Each entry is duplicated across the runtime `lequal` bit so the index
/// never folds to a direct call.
pub(super) const HOT_FLUSH: [HotFlushFn; 8] = [
    hot_flush_opaque,
    hot_flush_opaque,
    hot_flush_blend,
    hot_flush_blend,
    hot_flush_discard,
    hot_flush_discard,
    hot_flush_single,
    hot_flush_single,
];

pub(super) fn cold_flush_vrs(r: &mut Raster<'_>, _alive: u32, _early: u32, _front: bool) {
    r.flush_vrs();
}

pub(super) fn cold_flush_native_depth(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    let write_mask = alive & early;
    if write_mask != 0 {
        r.flush_native_depth(write_mask);
    }
}

pub(super) fn cold_flush_frag_depth(r: &mut Raster<'_>, alive: u32, _early: u32, front: bool) {
    r.flush_single_frag_depth(alive, front);
}

pub(super) fn cold_flush_mrt(r: &mut Raster<'_>, alive: u32, early: u32, front: bool) {
    r.flush_mrt(alive, early, front);
}

pub(super) fn cold_flush_mrt_generic_back(
    r: &mut Raster<'_>,
    alive: u32,
    early: u32,
    _front: bool,
) {
    r.flush_mrt_generic::<false>(alive, early);
}

pub(super) fn cold_flush_mrt_generic_front(
    r: &mut Raster<'_>,
    alive: u32,
    early: u32,
    _front: bool,
) {
    r.flush_mrt_generic::<true>(alive, early);
}

/// `0` = back-facing, `1` = front-facing generic MRT fallback. Two distinct entries keep
/// `wasm-opt` from inlining the per-pixel fallback back into `flush_mrt`.
pub(super) const MRT_GENERIC: [ColdFlushFn; 2] =
    [cold_flush_mrt_generic_back, cold_flush_mrt_generic_front];

pub(super) fn cold_flush_mrt_frag_depth(r: &mut Raster<'_>, alive: u32, _early: u32, front: bool) {
    r.flush_mrt_frag_depth(alive, front);
}

pub(super) fn cold_flush_f32_opaque(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_f32_target_quads(alive & early, false);
}

pub(super) fn cold_flush_f32_additive(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_f32_target_quads(alive & early, true);
}

/// `0` = opaque, `1` = additive.
pub(super) const F32_TARGET_FLUSH: [ColdFlushFn; 2] =
    [cold_flush_f32_opaque, cold_flush_f32_additive];

pub(super) type VrsF32FlushFn = for<'a, 'b> fn(&'a mut Raster<'b>);

pub(super) fn cold_vrs_f32_opaque(r: &mut Raster<'_>) {
    r.flush_vrs_f32::<false>();
}

pub(super) fn cold_vrs_f32_additive(r: &mut Raster<'_>) {
    r.flush_vrs_f32::<true>();
}

/// `0` = opaque, `1` = additive.
pub(super) const VRS_F32_FLUSH: [VrsF32FlushFn; 2] = [cold_vrs_f32_opaque, cold_vrs_f32_additive];

/// Runtime-indexed VRS cache flush dispatch, keeping the opaque and blend commit loops
/// out of `cold_flush_vrs` so its frame and code stay small.
pub(super) type VrsCacheFlushFn = for<'a, 'b, 'c, 'd> fn(
    &'a mut TileCache,
    &'b Batch,
    i32,
    i32,
    usize,
    bool,
    bool,
    u32,
    BlendFastKind,
    &'c mut [u64; 16],
    &'d mut [f32; 16],
) -> bool;

#[allow(clippy::too_many_arguments)]
pub(super) fn vrs_cache_flush_opaque(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    _kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    flush_vrs_opaque(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn vrs_cache_flush_blend(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    flush_vrs_blend(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        kind,
        hiz_written,
        hiz_written_z,
    )
}

/// `0` = opaque, `1` = fast blend.
pub(super) const VRS_CACHE_FLUSH: [VrsCacheFlushFn; 2] =
    [vrs_cache_flush_opaque, vrs_cache_flush_blend];

pub(super) type Rgba8TargetFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32) -> bool;

pub(super) fn target_flush_none(_r: &mut Raster<'_>, _mask: u32) -> bool {
    false
}

/// Untiled linear-RGBA8 flush: writes each quad's surviving lanes straight into the
/// target plane, one SIMD pack or blend per quad. Returns false when slot 0 is not a
/// linear RGBA8 plane, so the caller keeps the general path.
#[inline(never)]
pub(super) fn flush_rgba8_target_quads<const KIND: u8>(r: &mut Raster<'_>, mask: u32) -> bool {
    #[cfg(test)]
    {
        r.rgba8_target_flushes += 1;
    }
    let force = r.ctx.force_opaque_alpha;
    let alpha_or = if force { 0xFF00_0000 } else { 0 };
    let width = r.target.width as usize;
    let height = r.target.height as usize;
    let batch = &*r.batch;
    let RenderTarget { colors, .. } = &mut *r.target;
    let Some(Some(ColorPlane::Rgba8(plane))) = colors.get_mut(0) else {
        return false;
    };
    if plane.srgb {
        return false;
    }
    let bytes = &mut plane.bytes;
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let qm = (mask >> (ql * 4)) & 0xF;
        if qm == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let mut full = qm == 0xF
            && px0 >= 0
            && py0 >= 0
            && (px0 as usize) + 1 < width
            && (py0 as usize) + 1 < height;
        let top = if full {
            (py0 as usize * width + px0 as usize) * 4
        } else {
            0
        };
        let bot = top + width * 4;
        let mut dst = [0u32; 4];
        if full {
            let rows = (bytes.get(top..top + 8), bytes.get(bot..bot + 8));
            if let (Some(top_row), Some(bot_row)) = rows {
                if let (Ok(top_row), Ok(bot_row)) =
                    (<&[u8; 8]>::try_from(top_row), <&[u8; 8]>::try_from(bot_row))
                {
                    let top_word = u64::from_le_bytes(*top_row);
                    let bot_word = u64::from_le_bytes(*bot_row);
                    dst = [
                        top_word as u32,
                        (top_word >> 32) as u32,
                        bot_word as u32,
                        (bot_word >> 32) as u32,
                    ];
                } else {
                    full = false;
                }
            } else {
                full = false;
            }
        }
        if !full {
            for (li, slot) in dst.iter_mut().enumerate() {
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                    continue;
                }
                let base = (py as usize * width + px as usize) * 4;
                if let Some(px_bytes) = bytes.get(base..base + 4) {
                    if let Ok(px_bytes) = <&[u8; 4]>::try_from(px_bytes) {
                        *slot = u32::from_le_bytes(*px_bytes);
                    }
                }
            }
        }
        let sr = batch.outs[0][0].0[ql];
        let sg = batch.outs[0][1].0[ql];
        let sb = batch.outs[0][2].0[ql];
        let sa = batch.outs[0][3].0[ql];
        let out = blend_target_quad_kind::<KIND>(sr, sg, sb, sa, dst, alpha_or);
        if full {
            let top_out = (out[0] as u64) | ((out[1] as u64) << 32);
            let bot_out = (out[2] as u64) | ((out[3] as u64) << 32);
            if let Some(row) = bytes.get_mut(top..top + 8) {
                row.copy_from_slice(&top_out.to_le_bytes());
            }
            if let Some(row) = bytes.get_mut(bot..bot + 8) {
                row.copy_from_slice(&bot_out.to_le_bytes());
            }
            continue;
        }
        for (li, px_out) in out.iter().enumerate() {
            if qm & (1 << li) == 0 {
                continue;
            }
            let px = px0 + (li as i32 & 1);
            let py = py0 + (li as i32 >> 1);
            if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                continue;
            }
            let base = (py as usize * width + px as usize) * 4;
            if let Some(px_bytes) = bytes.get_mut(base..base + 4) {
                px_bytes.copy_from_slice(&px_out.to_le_bytes());
            }
        }
    }
    true
}

/// `0` opaque, the six `LinearBlendKind` families, and `7` the general fallback.
pub(super) const RGBA8_TARGET_FLUSH: [Rgba8TargetFlushFn; 8] = [
    flush_rgba8_target_quads::<0>,
    flush_rgba8_target_quads::<1>,
    flush_rgba8_target_quads::<2>,
    flush_rgba8_target_quads::<3>,
    flush_rgba8_target_quads::<4>,
    flush_rgba8_target_quads::<5>,
    flush_rgba8_target_quads::<6>,
    target_flush_none,
];

/// `0` = VRS, `1` = depth-only native kernel.
pub(super) const EARLY_COLD_FLUSH: [ColdFlushFn; 2] = [cold_flush_vrs, cold_flush_native_depth];
/// `0` = `gl_FragDepth` single, `1` = `gl_FragDepth` MRT, `2` = MRT.
pub(super) const LATE_COLD_FLUSH: [ColdFlushFn; 3] = [
    cold_flush_frag_depth,
    cold_flush_mrt_frag_depth,
    cold_flush_mrt,
];

/// Runtime-indexed covered-tile dispatch for untested draws, so the VRS and boundary
/// quad loop stays small and L1i-resident while the covered strategies keep their own
/// frames and register allocation.
pub(super) type UntestedCoveredFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect);

pub(super) fn untested_covered_affine(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_covered_affine(tri, tile);
}

pub(super) fn untested_covered_full(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect) {
    r.tile_tri_opaque_untested_full(tri, tile);
}

/// `0` = covered affine box, `1` = full covered tile.
pub(super) const UNTESTED_COVERED: [UntestedCoveredFn; 2] =
    [untested_covered_affine, untested_covered_full];

/// Runtime-indexed early-Z span dispatch: bit 2 `LEQUAL`, bit 1 VRS, bit 0 covered.
/// Each loop keeps its own frame and register allocation instead of one 42 KB function.
pub(super) type ZlessSpanFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32);

pub(super) fn zless_less_fine_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<false, false>(t, x0, y0, x1, y1);
}
pub(super) fn zless_less_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<false, true>(t, x0, y0, x1, y1);
}
pub(super) fn zless_less_vrs_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<false, false>(t, x0, y0, x1, y1);
}
pub(super) fn zless_less_vrs_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<false, true>(t, x0, y0, x1, y1);
}
pub(super) fn zless_lequal_fine_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<true, false>(t, x0, y0, x1, y1);
}
pub(super) fn zless_lequal_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_fine::<true, true>(t, x0, y0, x1, y1);
}
pub(super) fn zless_lequal_vrs_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<true, false>(t, x0, y0, x1, y1);
}
pub(super) fn zless_lequal_vrs_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_vrs::<true, true>(t, x0, y0, x1, y1);
}

pub(super) const ZLESS_SPANS: [ZlessSpanFn; 8] = [
    zless_less_fine_bounds,
    zless_less_fine_covered,
    zless_less_vrs_bounds,
    zless_less_vrs_covered,
    zless_lequal_fine_bounds,
    zless_lequal_fine_covered,
    zless_lequal_vrs_bounds,
    zless_lequal_vrs_covered,
];

/// Runtime-indexed constant-color dispatch for `tile_tri_opaque_zless`, keeping the
/// constant span paths out of the hot early-Z dispatcher's frame.
pub(super) type ZlessConstFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32, bool) -> bool;

pub(super) fn zless_const_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    interior: bool,
) -> bool {
    r.tile_tri_opaque_const::<false>(t, x0, y0, x1, y1, interior)
}
pub(super) fn zless_const_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    interior: bool,
) -> bool {
    r.tile_tri_opaque_const::<true>(t, x0, y0, x1, y1, interior)
}

/// `0` = `LESS`, `1` = `LEQUAL`, selected by the runtime `lequal` field.
pub(super) const ZLESS_CONST: [ZlessConstFn; 2] = [zless_const_less, zless_const_lequal];

/// Runtime-indexed VRS super-quad eval dispatch, so each eval keeps its own frame and
/// register allocation instead of living inside `tile_tri_vrs_coarse`.
pub(super) type VrsEvalCoveredFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, usize) -> bool;

pub(super) fn vrs_eval_covered_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_covered::<false>(t, sx, sy, lane_count)
}
pub(super) fn vrs_eval_covered_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad_covered::<true>(t, sx, sy, lane_count)
}

pub(super) const VRS_EVAL_COVERED: [VrsEvalCoveredFn; 2] =
    [vrs_eval_covered_less, vrs_eval_covered_lequal];

pub(super) type VrsEvalFn = for<'a, 'b> fn(
    &'a mut Raster<'b>,
    &PreparedTri,
    i32,
    i32,
    i32,
    i32,
    i32,
    i32,
    u32,
    usize,
) -> bool;

#[allow(clippy::too_many_arguments)]
pub(super) fn vrs_eval_less(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    flags: u32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad::<false>(t, sx, sy, x0, y0, x1, y1, flags, lane_count)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn vrs_eval_lequal(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    sx: i32,
    sy: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    flags: u32,
    lane_count: usize,
) -> bool {
    r.vrs_eval_superquad::<true>(t, sx, sy, x0, y0, x1, y1, flags, lane_count)
}

pub(super) const VRS_EVAL: [VrsEvalFn; 2] = [vrs_eval_less, vrs_eval_lequal];

/// Runtime-indexed tile-walk dispatch so the VRS, solid, and sampled walkers stay
/// out of `draw_primitives_with` and keep their own frames and register allocation.
/// Each entry is duplicated across the runtime `lequal` bit so the index never folds.
pub(super) type TileWalkFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, Rect, u32);

pub(super) fn tile_walk_vrs_coarse(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_vrs_coarse(tri, tile);
}
pub(super) fn tile_walk_solid(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_solid_or_stencil(tri, tile);
}
pub(super) fn tile_walk_sampled(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, aux: u32) {
    r.tile_tri_sampled_opaque(tri, tile, (aux & 0xFF) as u8, (aux >> 8) as u16);
}
/// `EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)`: read-only early-Z writes color only.
pub(super) const READ_ONLY_EQUAL: u8 = 0;
pub(super) const READ_ONLY_GREATER: u8 = 1;
pub(super) const READ_ONLY_GEQUAL: u8 = 2;

pub(super) fn tile_walk_equal(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_EQUAL>(tri, tile);
}
pub(super) fn tile_walk_greater(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_GREATER>(tri, tile);
}
pub(super) fn tile_walk_gequal(r: &mut Raster<'_>, tri: &PreparedTri, tile: Rect, _aux: u32) {
    r.tile_tri_read_only_zless::<READ_ONLY_GEQUAL>(tri, tile);
}
pub(super) fn tile_walk_depth_only_less(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    _aux: u32,
) {
    r.tile_tri_depth_only::<false>(tri, tile);
}
pub(super) fn tile_walk_depth_only_lequal(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    tile: Rect,
    _aux: u32,
) {
    r.tile_tri_depth_only::<true>(tri, tile);
}

/// `(code << 1) | lequal`: `0` = VRS coarse, `1` = solid/stencil, `2` = sampled,
/// `3` = equal early-Z, `4` = depth-only.
pub(super) const TILE_WALK: [TileWalkFn; 10] = [
    tile_walk_vrs_coarse,
    tile_walk_vrs_coarse,
    tile_walk_solid,
    tile_walk_solid,
    tile_walk_sampled,
    tile_walk_sampled,
    tile_walk_equal,
    tile_walk_equal,
    tile_walk_depth_only_less,
    tile_walk_depth_only_lequal,
];

/// Read-only depth-compare walkers indexed by `0` = `EQUAL`, `1` = `GREATER`, `2` = `GEQUAL`.
pub(super) const READ_ONLY_TILE_WALK: [TileWalkFn; 3] =
    [tile_walk_equal, tile_walk_greater, tile_walk_gequal];

/// Runtime-indexed point/line dispatch, keeping both loops out of `draw_primitives_with`.
pub(super) type PointLineFn =
    for<'a, 'b> fn(&'a mut Raster<'b>, PrimitiveMode, &[f32], usize, &mut usize) -> bool;

pub(super) fn draw_points_entry(
    r: &mut Raster<'_>,
    _mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    budget: &mut usize,
) -> bool {
    r.draw_points(vertices, stride, budget)
}
pub(super) fn draw_lines_entry(
    r: &mut Raster<'_>,
    mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    budget: &mut usize,
) -> bool {
    r.draw_lines(mode, vertices, stride, budget)
}

/// `0` = points, `1` = lines.
pub(super) const POINT_LINE_DRAW: [PointLineFn; 2] = [draw_points_entry, draw_lines_entry];

/// Runtime-indexed `gl_FragDepth` flush dispatch: `0` = cached, `1` = uncached target.
pub(super) type FragDepthFlushFn = for<'a, 'b> fn(&'a mut Raster<'b>, u32) -> bool;

pub(super) fn frag_depth_flush_cached(r: &mut Raster<'_>, alive: u32) -> bool {
    r.flush_single_frag_depth_cached(alive);
    true
}
pub(super) fn frag_depth_flush_target(r: &mut Raster<'_>, alive: u32) -> bool {
    r.flush_single_frag_depth_target(alive)
}

pub(super) const FRAG_DEPTH_FLUSH: [FragDepthFlushFn; 2] =
    [frag_depth_flush_cached, frag_depth_flush_target];
