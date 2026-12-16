// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Component-wise min or max of two packed RGBA8 pixels.
#[inline(always)]
pub(super) fn blend_minmax_px(dst: [u8; 4], src: [u8; 4], max: bool) -> [u8; 4] {
    let mut out = [0u8; 4];
    for c in 0..4 {
        out[c] = if max {
            dst[c].max(src[c])
        } else {
            dst[c].min(src[c])
        };
    }
    out
}

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let m = u32x4_max(u32x4_max(sr.0, sg.0), u32x4_max(sb.0, sa.0));
    Lane4(u32x4_le(m, i32x4_splat(0x3f80_0000))).mask_all()
}

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let rs = sr.to_f32s();
    let gs = sg.to_f32s();
    let bs = sb.to_f32s();
    let as_ = sa.to_f32s();
    (0..4).all(|i| {
        [rs[i], gs[i], bs[i], as_[i]]
            .iter()
            .all(|&v| (0.0..=1.0).contains(&v))
    })
}

/// Fixed-point blend families the `u16x8` helper reproduces.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlendFixedKind {
    SrcAlpha { alpha_one: bool },
    Premult,
    SrcAlphaOne { alpha: SrcAlphaOneAlpha },
}

/// Maps a fast blend kind to its fixed-point family, or `None` for the other formulas.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn blend_fixed_kind(kind: BlendFastKind) -> Option<BlendFixedKind> {
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => Some(BlendFixedKind::SrcAlpha { alpha_one }),
        BlendFastKind::Premult => Some(BlendFixedKind::Premult),
        BlendFastKind::SrcAlphaOne { alpha } => Some(BlendFixedKind::SrcAlphaOne { alpha }),
        _ => None,
    }
}

/// Exact `round(x / 255)` for `0..=65025` in fixed point, matching the SIMD pair helper.
#[cfg(test)]
#[inline(always)]
pub(super) fn fp_div255_scalar(x: u32) -> u32 {
    let r = x + 128;
    (r + (r >> 8)) >> 8
}

/// Scalar mirror of the `u16x8` fixed-point blend; used by the parity test on every target.
#[cfg(test)]
pub(super) fn blend_fixed_pixel(kind: BlendFixedKind, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let a = u32::from(src[3]);
    let inv = 255 - a;
    let mut out = [0u8; 4];
    match kind {
        BlendFixedKind::SrcAlpha { alpha_one } => {
            for (c, slot) in out.iter_mut().enumerate() {
                let x = u32::from(src[c]) * a + u32::from(dst[c]) * inv;
                *slot = fp_div255_scalar(x) as u8;
            }
            if alpha_one {
                out[3] = fp_div255_scalar(255 * a + u32::from(dst[3]) * inv) as u8;
            }
        }
        BlendFixedKind::Premult => {
            for (c, slot) in out.iter_mut().enumerate() {
                let v = u32::from(src[c]) + fp_div255_scalar(u32::from(dst[c]) * inv);
                *slot = v.min(255) as u8;
            }
        }
        BlendFixedKind::SrcAlphaOne { alpha } => {
            for c in 0..3 {
                let v = fp_div255_scalar(u32::from(src[c]) * a) + u32::from(dst[c]);
                out[c] = v.min(255) as u8;
            }
            let sa = match alpha {
                SrcAlphaOneAlpha::SrcAlpha => a,
                SrcAlphaOneAlpha::One => 255,
                SrcAlphaOneAlpha::Keep => 0,
            };
            let v = fp_div255_scalar(sa * a) + u32::from(dst[3]);
            out[3] = v.min(255) as u8;
        }
    }
    out
}

/// `u16x8` fixed-point `round(x / 255)` for `0..=65025` per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fp_div255_v128(x: v128) -> v128 {
    let r = i16x8_add(x, i16x8_splat(128));
    let hi = u16x8_shr(r, 8);
    u16x8_shr(i16x8_add(r, hi), 8)
}

/// Replaces the alpha lanes (3 and 7) of a two-pixel `u16x8` source with a constant.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fixed_alpha_lanes(src: v128, alpha: u16) -> v128 {
    let fill = i16x8_splat(alpha as i16);
    i16x8_shuffle::<0, 1, 2, 8, 4, 5, 6, 8>(src, fill)
}

/// Fixed-point blend family codes used by the const-generic pair helpers.
pub(super) const FIXED_SRC_ALPHA: u8 = 0;
pub(super) const FIXED_SRC_ALPHA_ONE_ALPHA: u8 = 1;
pub(super) const FIXED_PREMULT: u8 = 2;
pub(super) const FIXED_SRC_ALPHA_ONE: u8 = 3;
pub(super) const FIXED_SRC_ALPHA_ONE_ALPHA_ONE: u8 = 4;
pub(super) const FIXED_SRC_ALPHA_ONE_KEEP: u8 = 5;

/// Maps a fast blend kind to its fixed-point family code, or `None` for the other formulas.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_code(kind: BlendFastKind) -> Option<u8> {
    match kind {
        BlendFastKind::SrcAlpha { alpha_one: false } => Some(FIXED_SRC_ALPHA),
        BlendFastKind::SrcAlpha { alpha_one: true } => Some(FIXED_SRC_ALPHA_ONE_ALPHA),
        BlendFastKind::Premult => Some(FIXED_PREMULT),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => Some(FIXED_SRC_ALPHA_ONE),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => Some(FIXED_SRC_ALPHA_ONE_ALPHA_ONE),
        BlendFastKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => Some(FIXED_SRC_ALPHA_ONE_KEEP),
        _ => None,
    }
}

/// Blends two RGBA8 pixels at once in one `u16x8` vector, specialized on the family code.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_pair_u16_const<const KIND: u8>(src: v128, dst: v128) -> v128 {
    let a = i16x8_shuffle::<3, 3, 3, 3, 7, 7, 7, 7>(src, src);
    if KIND <= FIXED_SRC_ALPHA_ONE_ALPHA {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA {
            fixed_alpha_lanes(src, 255)
        } else {
            src
        };
        fp_div255_v128(i16x8_add(i16x8_mul(s, a), i16x8_mul(dst, inv)))
    } else if KIND == FIXED_PREMULT {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let d = fp_div255_v128(i16x8_mul(dst, inv));
        u16x8_min(i16x8_add(src, d), i16x8_splat(255))
    } else {
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA_ONE {
            fixed_alpha_lanes(src, 255)
        } else if KIND == FIXED_SRC_ALPHA_ONE_KEEP {
            fixed_alpha_lanes(src, 0)
        } else {
            src
        };
        let term = fp_div255_v128(i16x8_mul(s, a));
        u16x8_min(i16x8_add(term, dst), i16x8_splat(255))
    }
}

/// Blends two RGBA8 pixels at once in one `u16x8` vector for the fixed-point families.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_pair_u16(kind: BlendFixedKind, src: v128, dst: v128) -> v128 {
    match kind {
        BlendFixedKind::SrcAlpha { alpha_one: false } => {
            blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA>(src, dst)
        }
        BlendFixedKind::SrcAlpha { alpha_one: true } => {
            blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_ALPHA>(src, dst)
        }
        BlendFixedKind::Premult => blend_fixed_pair_u16_const::<FIXED_PREMULT>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(src, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => blend_fixed_pair_u16_const::<FIXED_SRC_ALPHA_ONE_KEEP>(src, dst),
    }
}

/// Loads two RGBA8 pixels as eight `u16` lanes, two pixels per vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fixed_dst_pair(p0: [u8; 4], p1: [u8; 4]) -> v128 {
    let word = (u32::from_le_bytes(p0) as u64) | ((u32::from_le_bytes(p1) as u64) << 32);
    u16x8_extend_low_u8x16(u64x2(word, 0))
}

/// Loads two adjacent RGBA8 pixels with one 64-bit load when they do not wrap.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fixed_dst_pair_at(cache: &TileCache, at: usize) -> Option<v128> {
    let row = cache.color.get(at..at + 2)?;
    let word = (u32::from_le_bytes(row[0]) as u64) | ((u32::from_le_bytes(row[1]) as u64) << 32);
    Some(u16x8_extend_low_u8x16(u64x2(word, 0)))
}

/// True when every lane of a single RGBA pixel lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn channels_in_unit(v: Lane4) -> bool {
    // Adding zero canonicalizes -0.0 so the bit compare matches the scalar range check.
    let v = v.add(Lane4::zero());
    Lane4(u32x4_le(v.0, i32x4_splat(0x3f80_0000))).mask_all()
}

/// Narrows two blended RGBA8 pixels from their `u16x8` result.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn narrow_fixed_pair(v: v128) -> ([u8; 4], [u8; 4]) {
    let bytes = u8x16_narrow_i16x8(v, v);
    (
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(bytes) as u32).to_le_bytes(),
    )
}

/// Packs a channel quad already proved finite and inside `0..=1` into bytes with the same
/// round-to-nearest as `pack_u8`; skips the NaN clamp and range bounds the unit check proved.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_u8_lanes_unit(v: Lane4) -> v128 {
    let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
    crate::math::trunc_i32_bounded_v128(scaled.0)
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    let clamp_lane = |v: Lane4| -> v128 {
        let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
        let i = trunc_i32_bounded_v128(scaled.0);
        i32x4_min(i, i32x4_splat(255))
    };
    let ri = clamp_lane(r);
    let gi = clamp_lane(g);
    let bi = clamp_lane(b);
    let ai = clamp_lane(a);
    let rgba = v128_or(
        v128_or(ri, i32x4_shl(gi, 8)),
        v128_or(i32x4_shl(bi, 16), i32x4_shl(ai, 24)),
    );
    [
        (i32x4_extract_lane::<0>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(rgba) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(rgba) as u32).to_le_bytes(),
    ]
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    pack_rgba8_quad(r, g, b, a)
}

/// Min/max blend of four pixels against four packed source pixels.
#[inline(never)]
pub(super) fn minmax_cached_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let s = pack_rgba8_quad_finite(sr, sg, sb, sa);
    let max = kind == BlendFastKind::Max;
    core::array::from_fn(|i| blend_minmax_px(dst[i], s[i], max))
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_cached_fixed_quad_const<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let packed = v128_or(
        v128_or(pack_u8_lanes_unit(sr), i32x4_shl(pack_u8_lanes_unit(sg), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes_unit(sb), 16),
            i32x4_shl(pack_u8_lanes_unit(sa), 24),
        ),
    );
    let out01 = blend_fixed_pair_u16_const::<KIND>(
        u16x8_extend_low_u8x16(packed),
        fixed_dst_pair(dst[0], dst[1]),
    );
    let out23 = blend_fixed_pair_u16_const::<KIND>(
        u16x8_extend_high_u8x16(packed),
        fixed_dst_pair(dst[2], dst[3]),
    );
    let bytes = u8x16_narrow_i16x8(out01, out23);
    [
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(bytes) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(bytes) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(bytes) as u32).to_le_bytes(),
    ]
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_cached_fixed_quad_kind(
    fixed: BlendFixedKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    match fixed {
        BlendFixedKind::SrcAlpha { alpha_one: false } => {
            blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::SrcAlpha { alpha_one: true } => {
            blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_ALPHA>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::Premult => {
            blend_cached_fixed_quad_const::<FIXED_PREMULT>(sr, sg, sb, sa, dst)
        }
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE>(sr, sg, sb, sa, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(sr, sg, sb, sa, dst),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => blend_cached_fixed_quad_const::<FIXED_SRC_ALPHA_ONE_KEEP>(sr, sg, sb, sa, dst),
    }
}

/// Fixed-point cached blend of a four-pixel quad, two pixels per `u16x8` vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn blend_cached_fixed_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> Option<[[u8; 4]; 4]> {
    let fixed = blend_fixed_kind(kind)?;
    Some(blend_cached_fixed_quad_kind(fixed, sr, sg, sb, sa, dst))
}

/// Clamps additive canvas blend outputs into the scalar `pack_u8` range before packing.
#[inline(always)]
pub(super) fn clamp_blend_channels(
    kind: BlendFastKind,
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
) -> (Lane4, Lane4, Lane4, Lane4) {
    if kind.needs_unit_clamp() {
        let zero = Lane4::zero();
        let one = Lane4::splat_f32(1.0);
        (
            r.max(zero).min(one),
            g.max(zero).min(one),
            b.max(zero).min(one),
            a.max(zero).min(one),
        )
    } else {
        (r, g, b, a)
    }
}

/// Float fast blend for a cached quad, outlined on wasm so the fixed-point path stays small.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn blend_cached_float_fast_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    let (or_, og, ob, oa) = clamp_blend_channels(kind, or_, og, ob, oa);
    pack_rgba8_quad_finite(or_, og, ob, oa)
}

/// Exact cached blend for a quad whose source channels all lie in `0..=1`.
#[inline(always)]
pub(super) fn blend_cached_fast_quad(
    kind: BlendFastKind,
    fixed: bool,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> Option<[[u8; 4]; 4]> {
    if matches!(
        kind,
        BlendFastKind::None | BlendFastKind::SrcAlphaAlphaReverse
    ) || !src_lanes_in_unit(sr, sg, sb, sa)
    {
        return None;
    }
    if matches!(kind, BlendFastKind::Min | BlendFastKind::Max) {
        return Some(minmax_cached_quad(kind, sr, sg, sb, sa, dst));
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if fixed {
            if let Some(px) = blend_cached_fixed_quad(kind, sr, sg, sb, sa, dst) {
                return Some(px);
            }
        }
        Some(blend_cached_float_fast_quad(kind, sr, sg, sb, sa, dst))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = fixed;
        let [dr, dg, db, da] = Lane4::transpose4([
            Lane4::from_u8x4(dst[0]),
            Lane4::from_u8x4(dst[1]),
            Lane4::from_u8x4(dst[2]),
            Lane4::from_u8x4(dst[3]),
        ]);
        let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
        let (or_, og, ob, oa) = clamp_blend_channels(kind, or_, og, ob, oa);
        Some(pack_rgba8_quad_finite(or_, og, ob, oa))
    }
}

/// Non-fixed cached blend path, outlined so the fixed-point flush loop stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_cached_generic_quad(
    kind: BlendFastKind,
    fixed: bool,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    match blend_cached_fast_quad(kind, fixed, sr, sg, sb, sa, dst) {
        Some(px) => px,
        None => blend_cached_float_quad(kind, sr, sg, sb, sa, dst),
    }
}

/// Float fallback for cached blend quads whose source is outside the in-range fast set.
#[cold]
#[inline(never)]
pub(super) fn blend_cached_float_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    pack_rgba8_quad(or_, og, ob, oa)
}

/// Blends one cached quad from the source lanes, stores its live pixels, and returns dirty rows.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_quad_store<const FIXED: bool, const KIND: u8>(
    kind: BlendFastKind,
    cache: &mut TileCache,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    idx: usize,
    qm: u32,
    alpha_or: u32,
) -> u32 {
    let at0 = idx;
    let at1 = (idx + 1) & TILE_MASK;
    let at2 = (idx + TILE_STRIDE) & TILE_MASK;
    let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
    let [p0, p1, p2, p3] = {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            if FIXED && src_lanes_in_unit(sr, sg, sb, sa) {
                let dst = [
                    cache.color[at0],
                    cache.color[at1],
                    cache.color[at2],
                    cache.color[at3],
                ];
                blend_cached_fixed_quad_const::<KIND>(sr, sg, sb, sa, dst)
            } else {
                let dst = [
                    cache.color[at0],
                    cache.color[at1],
                    cache.color[at2],
                    cache.color[at3],
                ];
                blend_cached_generic_quad(kind, false, sr, sg, sb, sa, dst)
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let _ = (FIXED, KIND, sr, sg, sb, sa);
            let dst = [
                cache.color[at0],
                cache.color[at1],
                cache.color[at2],
                cache.color[at3],
            ];
            blend_cached_generic_quad(kind, false, sr, sg, sb, sa, dst)
        }
    };
    let p0 = or_packed_px(p0, alpha_or);
    let p1 = or_packed_px(p1, alpha_or);
    let p2 = or_packed_px(p2, alpha_or);
    let p3 = or_packed_px(p3, alpha_or);
    let mut dirty = 0u32;
    if qm == 0xF {
        cache.color[at0] = p0;
        cache.color[at1] = p1;
        cache.color[at2] = p2;
        cache.color[at3] = p3;
        dirty |= row_mask(at0) | row_mask(at2);
    } else {
        if qm & 1 != 0 {
            cache.color[at0] = p0;
            dirty |= row_mask(at0);
        }
        if qm & 2 != 0 {
            cache.color[at1] = p1;
            dirty |= row_mask(at1);
        }
        if qm & 4 != 0 {
            cache.color[at2] = p2;
            dirty |= row_mask(at2);
        }
        if qm & 8 != 0 {
            cache.color[at3] = p3;
            dirty |= row_mask(at3);
        }
    }
    dirty
}

/// Runtime-indexed depth-free blend loop for the tile cache.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_nodepth_loop<const FIXED: bool, const KIND: u8>(
    batch: &Batch,
    cache: &mut TileCache,
    tile: Rect,
    write_mask: u32,
    kind: BlendFastKind,
    alpha_or: u32,
    _write_depth: bool,
    _func: CompareFunc,
) {
    let mut dirty_c = 0u32;
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let qm = (write_mask >> (ql * 4)) & 0xF;
        if qm != 0 {
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let idx = (((py0 - tile.y) * TILE_STRIDE as i32 + (px0 - tile.x)) as usize) & TILE_MASK;
            dirty_c |= blend_cached_quad_store::<FIXED, KIND>(
                kind,
                cache,
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                idx,
                qm,
                alpha_or,
            );
        }
    }
    cache.dirty_color |= dirty_c;
}

/// Runtime-indexed depth-tested blend loop for the tile cache.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_depth_loop<const FIXED: bool, const KIND: u8>(
    batch: &Batch,
    cache: &mut TileCache,
    tile: Rect,
    write_mask: u32,
    kind: BlendFastKind,
    alpha_or: u32,
    write_depth: bool,
    func: CompareFunc,
) {
    let mut dirty_c = 0u32;
    let mut dirty_d = 0u32;
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let mut qm = (write_mask >> (ql * 4)) & 0xF;
        if qm != 0 {
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let idx = (((py0 - tile.y) * TILE_STRIDE as i32 + (px0 - tile.x)) as usize) & TILE_MASK;
            let at0 = idx;
            let at1 = (idx + 1) & TILE_MASK;
            let at2 = (idx + TILE_STRIDE) & TILE_MASK;
            let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
            let zl = sanitize_depth_lane(batch.depth[ql]);
            // A discard draw deferred its depth test to this flush; the others re-check
            // against the same cache values early-Z saw, so both stay bit-identical.
            let cur = Lane4::from_f32s(
                cache.depth[at0],
                cache.depth[at1],
                cache.depth[at2],
                cache.depth[at3],
            );
            let pass = match func {
                CompareFunc::Less => zl.lt(cur),
                CompareFunc::Lequal => zl.le(cur),
                CompareFunc::Equal => zl.eq(cur),
                CompareFunc::Greater => zl.gt(cur),
                CompareFunc::Gequal => zl.ge(cur),
                _ => Lane4::all_ones(),
            };
            qm &= pass.bitmask();
            if qm != 0 {
                if write_depth {
                    let zs = zl.to_f32s();
                    let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
                    if qm == 0xF {
                        cache.depth[at0] = z0;
                        cache.depth[at1] = z1;
                        cache.depth[at2] = z2;
                        cache.depth[at3] = z3;
                        dirty_d |= row_mask(at0) | row_mask(at2);
                    } else {
                        if qm & 1 != 0 {
                            cache.depth[at0] = z0;
                            dirty_d |= row_mask(at0);
                        }
                        if qm & 2 != 0 {
                            cache.depth[at1] = z1;
                            dirty_d |= row_mask(at1);
                        }
                        if qm & 4 != 0 {
                            cache.depth[at2] = z2;
                            dirty_d |= row_mask(at2);
                        }
                        if qm & 8 != 0 {
                            cache.depth[at3] = z3;
                            dirty_d |= row_mask(at3);
                        }
                    }
                }
                dirty_c |= blend_cached_quad_store::<FIXED, KIND>(
                    kind,
                    cache,
                    batch.outs[0][0].0[ql],
                    batch.outs[0][1].0[ql],
                    batch.outs[0][2].0[ql],
                    batch.outs[0][3].0[ql],
                    idx,
                    qm,
                    alpha_or,
                );
            }
        }
    }
    cache.dirty_color |= dirty_c;
    cache.dirty_depth |= dirty_d;
}

/// Runtime-indexed blend loop dispatch: `0` skips depth entirely, `1` tests depth.
pub(super) type BlendCachedLoopFn =
    for<'a, 'b> fn(&'a Batch, &'b mut TileCache, Rect, u32, BlendFastKind, u32, bool, CompareFunc);

impl<'a> Raster<'a> {
    /// Runtime-indexed blend flush dispatch so each fixed-point family keeps its own
    /// compact, monomorphic quad loop and the generic fallback stays out of line.
    #[inline(never)]
    pub(super) fn flush_alpha_blend_cached(&mut self, write_mask: u32) {
        let idx = {
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            {
                if self.flush_vrs_2x2 {
                    blend_fixed_code(self.blend_fast).map_or(6, usize::from)
                } else {
                    6
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            {
                let _ = self.flush_vrs_2x2;
                6
            }
        };
        BLEND_CACHED_FLUSH[idx](self, write_mask);
    }

    /// 4-wide alpha blend into the loaded tile cache: one SIMD formula per quad, with
    /// destination pixels read and written in place so painter's order survives. `div_255`
    /// turns the destination bytes into f32, so the flush issues no vector divides.
    #[inline(never)]
    pub(super) fn flush_alpha_blend_cached_impl<const FIXED: bool, const KIND: u8>(
        &mut self,
        write_mask: u32,
    ) {
        let tile = *self.tile;
        let kind = self.blend_fast;
        let depth_test = self.flush_depth_test;
        let write_depth = self.flush_write_depth;
        let func = self.flush_depth_func;
        let alpha_or = self.flush_alpha_or;
        if self.cache.is_none() {
            return;
        }
        let mut rows = 0u32;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (write_mask >> (ql * 4)) & 0xF;
            if qm != 0 {
                rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
            }
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let table: [BlendCachedLoopFn; 2] = [
            blend_cached_nodepth_loop::<FIXED, KIND>,
            blend_cached_depth_loop::<FIXED, KIND>,
        ];
        table[usize::from(depth_test)](
            batch,
            cache,
            tile,
            write_mask,
            kind,
            alpha_or,
            write_depth,
            func,
        );
    }
}
