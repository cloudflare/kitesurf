// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::i64x2_extract_lane;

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
    r.flush_f32_target_quads::<false>(alive & early);
}

pub(super) fn cold_flush_f32_additive(r: &mut Raster<'_>, alive: u32, early: u32, _front: bool) {
    r.flush_f32_target_quads::<true>(alive & early);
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

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type QuadWords = v128;
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
type QuadWords = [u32; 4];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn quad_words_from_rows(top: u64, bot: u64) -> QuadWords {
    u64x2(top, bot)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn quad_words_from_rows(top: u64, bot: u64) -> QuadWords {
    [
        top as u32,
        (top >> 32) as u32,
        bot as u32,
        (bot >> 32) as u32,
    ]
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn dst_channel_v128(words: v128, shift: u32) -> Lane4 {
    let c = v128_and(i32x4_shr(words, shift), i32x4_splat(0xFF));
    Lane4(f32x4_convert_u32x4(c))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_rgba8_quad_v128(r: Lane4, g: Lane4, b: Lane4, a: Lane4, alpha_or: u32) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    let px = v128_or(
        v128_or(pack_u8_lanes(r), i32x4_shl(pack_u8_lanes(g), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes(b), 16),
            i32x4_shl(pack_u8_lanes(a), 24),
        ),
    );
    #[cfg(not(target_feature = "relaxed-simd"))]
    let px = {
        let rg = i16x8_narrow_i32x4(pack_u8_lanes(r), pack_u8_lanes(g));
        let ba = i16x8_narrow_i32x4(pack_u8_lanes(b), pack_u8_lanes(a));
        let planar = u8x16_narrow_i16x8(rg, ba);
        i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar)
    };
    v128_or(px, i32x4_splat(alpha_or as i32))
}

/// Blends one quad as four packed RGBA8 words, matching `blend_target_quad_kind`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_target_quad_words_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: QuadWords,
    alpha_or: u32,
) -> QuadWords {
    if KIND == 0 {
        return pack_rgba8_quad_v128(sr, sg, sb, sa, alpha_or);
    }
    let inv = Lane4::splat_f32(1.0).sub(sa);
    let r = blend_target_channel::<KIND>(sr, sa, div_255(dst_channel_v128(dst, 0)), inv);
    let mut packed = pack_u8_lanes(r);
    let g = blend_target_channel::<KIND>(sg, sa, div_255(dst_channel_v128(dst, 8)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(g), 8));
    let b = blend_target_channel::<KIND>(sb, sa, div_255(dst_channel_v128(dst, 16)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(b), 16));
    let a = blend_target_alpha::<KIND>(sa, div_255(dst_channel_v128(dst, 24)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(a), 24));
    v128_or(packed, i32x4_splat(alpha_or as i32))
}

/// Blends one quad as four packed RGBA8 words, matching `blend_target_quad_kind`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn blend_target_quad_words_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: QuadWords,
    alpha_or: u32,
) -> QuadWords {
    blend_target_quad_kind::<KIND>(sr, sg, sb, sa, dst, alpha_or)
}

/// Blends one quad as packed RGBA8 words for a runtime blend family `0..=6`.
#[inline(always)]
fn blend_target_quad_words(
    kind: u8,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: QuadWords,
    alpha_or: u32,
) -> QuadWords {
    match kind {
        0 => blend_target_quad_words_kind::<0>(sr, sg, sb, sa, dst, alpha_or),
        1 => blend_target_quad_words_kind::<1>(sr, sg, sb, sa, dst, alpha_or),
        2 => blend_target_quad_words_kind::<2>(sr, sg, sb, sa, dst, alpha_or),
        3 => blend_target_quad_words_kind::<3>(sr, sg, sb, sa, dst, alpha_or),
        4 => blend_target_quad_words_kind::<4>(sr, sg, sb, sa, dst, alpha_or),
        5 => blend_target_quad_words_kind::<5>(sr, sg, sb, sa, dst, alpha_or),
        _ => blend_target_quad_words_kind::<6>(sr, sg, sb, sa, dst, alpha_or),
    }
}

/// Blends one quad as four packed words for a runtime blend family `0..=6`.
#[inline(always)]
fn blend_target_quad_scalar(
    kind: u8,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [u32; 4],
    alpha_or: u32,
) -> [u32; 4] {
    let words = blend_target_quad_words(
        kind,
        sr,
        sg,
        sb,
        sa,
        quad_words_from_rows(
            u64::from(dst[0]) | (u64::from(dst[1]) << 32),
            u64::from(dst[2]) | (u64::from(dst[3]) << 32),
        ),
        alpha_or,
    );
    let (lo, hi) = packed_row_pair(words);
    [lo as u32, (lo >> 32) as u32, hi as u32, (hi >> 32) as u32]
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn packed_row_pair(packed: QuadWords) -> (u64, u64) {
    (
        i64x2_extract_lane::<0>(packed) as u64,
        i64x2_extract_lane::<1>(packed) as u64,
    )
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn packed_row_pair(packed: QuadWords) -> (u64, u64) {
    (
        (packed[0] as u64) | ((packed[1] as u64) << 32),
        (packed[2] as u64) | ((packed[3] as u64) << 32),
    )
}

/// Untiled linear-RGBA8 flush: writes each quad's surviving lanes straight into the
/// target plane, one SIMD pack or blend per quad. `kind` is `0` opaque or the blend
/// family plus one. Returns false when slot 0 is not a linear RGBA8 plane, so the
/// caller keeps the general path.
#[inline(never)]
pub(super) fn flush_rgba8_target_quads(r: &mut Raster<'_>, mask: u32, kind: u8) -> bool {
    #[cfg(test)]
    {
        r.rgba8_target_flushes += 1;
    }
    let force = r.ctx.force_opaque_alpha;
    let alpha_or = if force { 0xFF00_0000 } else { 0 };
    let width = r.target.width as usize;
    let height = r.target.height as usize;
    let batch = &*r.batch;
    if mask != 0 {
        r.target.samples_passed = true;
    }
    let RenderTarget { colors, .. } = &mut *r.target;
    let Some(Some(ColorPlane::Rgba8(plane))) = colors.get_mut(0) else {
        return false;
    };
    if plane.srgb {
        return false;
    }
    let bytes = &mut plane.bytes;
    let Some(row_bytes) = width.checked_mul(4) else {
        return false;
    };
    let Some(plane_len) = row_bytes.checked_mul(height) else {
        return false;
    };
    if bytes.len() < plane_len {
        return false;
    }
    let quads = batch.quads.min(QUADS_PER_BATCH);
    for q in 0..quads {
        let ql = q & QUAD_MASK;
        let qm = (mask >> (ql * 4)) & 0xF;
        if qm == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let sr = batch.outs[0][0].0[ql];
        let sg = batch.outs[0][1].0[ql];
        let sb = batch.outs[0][2].0[ql];
        let sa = batch.outs[0][3].0[ql];
        let full = qm == 0xF
            && px0 >= 0
            && py0 >= 0
            && (px0 as usize) + 1 < width
            && (py0 as usize) + 1 < height;
        if full {
            let top = (py0 as usize * width + px0 as usize) * 4;
            let bot = top + row_bytes;
            if let Some(span) = bytes.get_mut(top..bot + 8) {
                let Some((top_row, rest)) = span.split_at_mut_checked(8) else {
                    continue;
                };
                let Some(bot_row) = rest.get_mut(row_bytes - 8..) else {
                    continue;
                };
                let Ok(top_row) = <&mut [u8; 8]>::try_from(top_row) else {
                    continue;
                };
                let Ok(bot_row) = <&mut [u8; 8]>::try_from(bot_row) else {
                    continue;
                };
                let top_word = u64::from_le_bytes(*top_row);
                let bot_word = u64::from_le_bytes(*bot_row);
                let packed = blend_target_quad_words(
                    kind,
                    sr,
                    sg,
                    sb,
                    sa,
                    quad_words_from_rows(top_word, bot_word),
                    alpha_or,
                );
                let (top_out, bot_out) = packed_row_pair(packed);
                *top_row = top_out.to_le_bytes();
                *bot_row = bot_out.to_le_bytes();
                continue;
            }
        }
        let mut dst = [0u32; 4];
        for (li, slot) in dst.iter_mut().enumerate() {
            if qm & (1 << li) == 0 {
                continue;
            }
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
        let out = blend_target_quad_scalar(kind, sr, sg, sb, sa, dst, alpha_or);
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

/// One table entry per blend family so `wasm-opt` keeps the table indirect.
macro_rules! rgba8_target_flush_entry {
    ($name:ident, $kind:expr) => {
        pub(super) fn $name(r: &mut Raster<'_>, mask: u32) -> bool {
            flush_rgba8_target_quads(r, mask, $kind)
        }
    };
}
rgba8_target_flush_entry!(target_flush_kind_0, 0);
rgba8_target_flush_entry!(target_flush_kind_1, 1);
rgba8_target_flush_entry!(target_flush_kind_2, 2);
rgba8_target_flush_entry!(target_flush_kind_3, 3);
rgba8_target_flush_entry!(target_flush_kind_4, 4);
rgba8_target_flush_entry!(target_flush_kind_5, 5);
rgba8_target_flush_entry!(target_flush_kind_6, 6);

/// `0` opaque, the six `LinearBlendKind` families, and `7` the general fallback.
pub(super) const RGBA8_TARGET_FLUSH: [Rgba8TargetFlushFn; 8] = [
    target_flush_kind_0,
    target_flush_kind_1,
    target_flush_kind_2,
    target_flush_kind_3,
    target_flush_kind_4,
    target_flush_kind_5,
    target_flush_kind_6,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gl::GlQuality;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::shader::CompiledProgram;

    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(1.0); }
"#;

    fn test_program() -> CompiledProgram {
        compile_and_link(VS, FS, GlApi::WebGl1, &[]).expect("program links")
    }

    fn initial_byte(i: usize) -> u8 {
        let p = i >> 2;
        let v = match i & 3 {
            0 => p,
            1 => p.wrapping_mul(3),
            2 => p.wrapping_mul(5),
            _ => p.wrapping_mul(7),
        };
        (v & 0xFF) as u8
    }

    fn default_bytes(width: u32, height: u32) -> Vec<u8> {
        (0..width as usize * height as usize * 4)
            .map(initial_byte)
            .collect()
    }

    fn set_quads(batch: &mut Batch, positions: &[(i32, i32)], src: &[[f32; 4]; 4]) {
        batch.quads = positions.len().min(QUADS_PER_BATCH);
        for (ql, &(qx, qy)) in positions.iter().take(QUADS_PER_BATCH).enumerate() {
            batch.qx[ql] = qx;
            batch.qy[ql] = qy;
            for (c, out) in batch.outs[0].iter_mut().enumerate() {
                out.0[ql] = Lane4::from_f32s(src[0][c], src[1][c], src[2][c], src[3][c]);
            }
        }
    }

    fn flush_target(
        prog: &CompiledProgram,
        kind: u8,
        t: &mut RenderTarget,
        force: bool,
        quality: GlQuality,
        mask: u32,
        setup: impl FnOnce(&mut Batch),
    ) -> bool {
        let st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: t.width as i32,
                h: t.height as i32,
            },
            force_opaque_alpha: force,
            ..DrawState::default()
        };
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        setup(&mut batch);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: t.width as i32,
            h: t.height as i32,
        };
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: tile,
            height: t.height as f32,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: false,
            has_stencil: false,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: false,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: force,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: quality.vrs_2x2,
        });
        let mut raster = Raster::new(
            &mut ctx,
            &[],
            &[],
            &mut batch,
            t,
            None,
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        assert!(kind <= 6, "kind {kind} has no target flush");
        flush_rgba8_target_quads(&mut raster, mask, kind)
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_kind(
        prog: &CompiledProgram,
        kind: u8,
        width: u32,
        height: u32,
        force: bool,
        quality: GlQuality,
        mask: u32,
        init: &[u8],
        setup: impl FnOnce(&mut Batch),
    ) -> (Vec<u8>, bool) {
        let mut t = RenderTarget::new(width, height, false, false).expect("target");
        {
            let Some(ColorPlane::Rgba8(px)) = t.colors[0].as_mut() else {
                panic!("linear RGBA8 plane");
            };
            px.bytes.copy_from_slice(init);
        }
        let ok = flush_target(prog, kind, &mut t, force, quality, mask, setup);
        (t.primary_rgba8().expect("rgba8").to_vec(), ok)
    }

    fn blend_kind(kind: u8) -> Option<LinearBlendKind> {
        match kind {
            1 => Some(LinearBlendKind::SrcAlpha),
            2 => Some(LinearBlendKind::AlphaOne),
            3 => Some(LinearBlendKind::KeepAlpha),
            4 => Some(LinearBlendKind::Premult),
            5 => Some(LinearBlendKind::OneOne),
            6 => Some(LinearBlendKind::SrcAlphaOne),
            _ => None,
        }
    }

    fn reference_flush(
        kind: u8,
        width: usize,
        height: usize,
        force: bool,
        init: &[u8],
        batch: &Batch,
        mask: u32,
    ) -> Vec<u8> {
        let mut bytes = init.to_vec();
        let quads = batch.quads.min(QUADS_PER_BATCH);
        for q in 0..quads {
            let ql = q & QUAD_MASK;
            let qm = (mask >> (ql * 4)) & 0xF;
            if qm == 0 {
                continue;
            }
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let sr = batch.outs[0][0].0[ql].to_f32s();
            let sg = batch.outs[0][1].0[ql].to_f32s();
            let sb = batch.outs[0][2].0[ql].to_f32s();
            let sa = batch.outs[0][3].0[ql].to_f32s();
            for li in 0..4usize {
                if qm & (1 << li) == 0 {
                    continue;
                }
                let px = px0 + (li as i32 & 1);
                let py = py0 + (li as i32 >> 1);
                if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                    continue;
                }
                let base = (py as usize * width + px as usize) * 4;
                let dst = [
                    bytes[base],
                    bytes[base + 1],
                    bytes[base + 2],
                    bytes[base + 3],
                ];
                let src = [sr[li], sg[li], sb[li], sa[li]];
                let out = match blend_kind(kind) {
                    Some(kind) => force_alpha_packed(blend_linear_px(dst, src, kind), force),
                    None => force_alpha_packed(
                        [
                            pack_u8(src[0]),
                            pack_u8(src[1]),
                            pack_u8(src[2]),
                            pack_u8(src[3]),
                        ],
                        force,
                    ),
                };
                bytes[base..base + 4].copy_from_slice(&out);
            }
        }
        bytes
    }

    const NORMAL_SRC: [[f32; 4]; 4] = [
        [0.9, 0.1, 0.2, 0.5],
        [0.8, 0.25, 0.5, 1.0],
        [0.0, 1.0, 0.5, 0.0],
        [0.3, 0.6, 0.9, 1.0 / 255.0],
    ];

    const EDGE_SRC: [[f32; 4]; 4] = [
        [f32::NAN, 0.5, 0.5, 0.5],
        [f32::INFINITY, 0.25, 0.5, 0.5],
        [-1.0, 2.0, 0.5, 1.5],
        [1.5, -0.2, 0.25, 0.75],
    ];

    const SATURATE_SRC: [[f32; 4]; 4] = [
        [1.0, 1.0, 1.0, 1.0],
        [0.9, 0.9, 0.9, 0.9],
        [0.5, 0.5, 0.5, 0.5],
        [0.0, 0.0, 0.0, 0.0],
    ];

    type FlushConfig = (u32, u32, [(i32, i32); 4], u32);

    #[test]
    fn rgba8_target_flush_matches_scalar_reference_across_kinds_masks_and_edges() {
        let prog = test_program();
        let configs: [FlushConfig; 3] = [
            (
                7,
                5,
                [(0, 0), (2, 0), (-1, -1), (5, 3)],
                0xF | (0x5 << 4) | (0xF << 8) | (0xA << 12),
            ),
            (
                6,
                6,
                [(1, 1), (2, 2), (3, 1), (4, 4)],
                0xF | (0x7 << 4) | (0xF << 8) | (0xF << 12),
            ),
            (
                5,
                5,
                [(0, 0), (2, 0), (0, 2), (2, 2)],
                0x5 | (0xA << 4) | (0x1 << 8) | (0x8 << 12),
            ),
        ];
        let sources = [NORMAL_SRC, EDGE_SRC, SATURATE_SRC];
        for kind in 0..=6u8 {
            for force in [false, true] {
                for (width, height, positions, mask) in &configs {
                    for src in &sources {
                        let init = default_bytes(*width, *height);
                        let setup = {
                            let positions = *positions;
                            let src = *src;
                            move |batch: &mut Batch| set_quads(batch, &positions, &src)
                        };
                        let (got, ok) = flush_kind(
                            &prog,
                            kind,
                            *width,
                            *height,
                            force,
                            GlQuality::exact(),
                            *mask,
                            &init,
                            setup,
                        );
                        assert!(ok, "kind={kind} force={force}");
                        let mut ref_batch = Box::new(Batch::default());
                        ref_batch.reset(0);
                        set_quads(&mut ref_batch, positions, src);
                        let want = reference_flush(
                            kind,
                            *width as usize,
                            *height as usize,
                            force,
                            &init,
                            &ref_batch,
                            *mask,
                        );
                        assert_eq!(got, want, "kind={kind} force={force} size={width}x{height}");
                    }
                }
            }
        }
    }

    #[test]
    fn rgba8_target_flush_kind5_saturates_every_destination_byte() {
        let prog = test_program();
        let width = 8u32;
        let height = 8u32;
        let positions = [(0, 0), (2, 0), (0, 2), (2, 2)];
        let mask = 0xFFFFu32;
        let src = [
            [0.75, 0.25, 0.5, 0.125],
            [0.9, 0.1, 0.8, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.5, 0.5, 0.5, 0.5],
        ];
        for force in [false, true] {
            for batch_idx in 0..16u32 {
                let mut init = default_bytes(width, height);
                for idx in 0..16u32 {
                    let p = batch_idx * 16 + idx;
                    let q = idx / 4;
                    let li = idx % 4;
                    let x = ((q & 1) * 2 + (li & 1)) as usize;
                    let y = ((q >> 1) * 2 + (li >> 1)) as usize;
                    let base = (y * width as usize + x) * 4;
                    let bytes = [
                        p as u8,
                        p.wrapping_mul(3) as u8,
                        p.wrapping_mul(5) as u8,
                        p.wrapping_mul(7) as u8,
                    ];
                    init[base..base + 4].copy_from_slice(&bytes);
                }
                let setup = move |batch: &mut Batch| set_quads(batch, &positions, &src);
                let (got, ok) = flush_kind(
                    &prog,
                    5,
                    width,
                    height,
                    force,
                    GlQuality::exact(),
                    mask,
                    &init,
                    setup,
                );
                assert!(ok, "force={force} batch={batch_idx}");
                let mut ref_batch = Box::new(Batch::default());
                ref_batch.reset(0);
                set_quads(&mut ref_batch, &positions, &src);
                let want = reference_flush(
                    5,
                    width as usize,
                    height as usize,
                    force,
                    &init,
                    &ref_batch,
                    mask,
                );
                assert_eq!(got, want, "force={force} batch={batch_idx}");
            }
        }
    }

    #[test]
    fn rgba8_target_flush_is_identical_for_exact_and_balanced_quality() {
        let prog = test_program();
        let width = 6u32;
        let height = 6u32;
        let positions = [(1, 1), (2, 2), (4, 4), (-1, 0)];
        let mask = 0xF | (0x7 << 4) | (0x5 << 8) | (0xA << 12);
        let init = default_bytes(width, height);
        for kind in 0..=6u8 {
            for force in [false, true] {
                let make_setup = || {
                    move |batch: &mut Batch| {
                        set_quads(batch, &positions, &NORMAL_SRC);
                    }
                };
                let (exact, ok_exact) = flush_kind(
                    &prog,
                    kind,
                    width,
                    height,
                    force,
                    GlQuality::exact(),
                    mask,
                    &init,
                    make_setup(),
                );
                let (balanced, ok_balanced) = flush_kind(
                    &prog,
                    kind,
                    width,
                    height,
                    force,
                    GlQuality::balanced(),
                    mask,
                    &init,
                    make_setup(),
                );
                assert!(ok_exact && ok_balanced, "kind={kind} force={force}");
                assert_eq!(exact, balanced, "kind={kind} force={force}");
            }
        }
    }

    #[test]
    fn rgba8_target_flush_rejects_srgb_and_short_planes() {
        let prog = test_program();
        let positions = [(0, 0), (2, 0), (0, 2), (2, 2)];
        let setup = || move |batch: &mut Batch| set_quads(batch, &positions, &NORMAL_SRC);
        let mut srgb = RenderTarget::new(8, 8, false, false).expect("target");
        srgb.colors[0] = Some(ColorPlane::new_srgb8_alpha8(8, 8));
        let srgb_before = srgb.primary_rgba8().expect("rgba8").to_vec();
        assert!(!flush_target(
            &prog,
            5,
            &mut srgb,
            false,
            GlQuality::exact(),
            0xFFFF,
            setup(),
        ));
        assert_eq!(srgb.primary_rgba8().expect("rgba8"), srgb_before);

        let mut short = RenderTarget::new(8, 8, false, false).expect("target");
        {
            let Some(ColorPlane::Rgba8(px)) = short.colors[0].as_mut() else {
                panic!("rgba8");
            };
            px.bytes.truncate(16);
        }
        let short_before = short.primary_rgba8().expect("rgba8").to_vec();
        assert!(!flush_target(
            &prog,
            5,
            &mut short,
            false,
            GlQuality::exact(),
            0xFFFF,
            setup(),
        ));
        assert_eq!(short.primary_rgba8().expect("rgba8"), short_before);
    }
}
