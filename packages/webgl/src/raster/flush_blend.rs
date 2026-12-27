// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{i64x2_extract_lane, u8x16_add_sat};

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

/// Maps a fixed-point family code to its blend family.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fixed_kind_from_code(code: u8) -> BlendFixedKind {
    match code {
        FIXED_SRC_ALPHA => BlendFixedKind::SrcAlpha { alpha_one: false },
        FIXED_SRC_ALPHA_ONE_ALPHA => BlendFixedKind::SrcAlpha { alpha_one: true },
        FIXED_PREMULT => BlendFixedKind::Premult,
        FIXED_SRC_ALPHA_ONE => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        },
        FIXED_SRC_ALPHA_ONE_ALPHA_ONE => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        },
        _ => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        },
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

/// Const-generic dispatch code for the saturating `ONE`/`ONE` cached blend, kept distinct
/// from the fixed-point family codes `0..=5` that share the same loop template.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) const BLEND_QUAD_ONE_ONE: u8 = 6;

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

/// True for fixed-point families whose opaque alpha-255 output is exactly the source pixel.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fixed_overwrites_opaque(kind: u8) -> bool {
    matches!(
        kind,
        FIXED_SRC_ALPHA | FIXED_SRC_ALPHA_ONE_ALPHA | FIXED_PREMULT
    )
}

/// Blends two RGBA8 pixels in `src` against two row destinations, sharing the source-side
/// blend factors across both destinations. The const-generic wrapper below handles one.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_pair_u16_both<const KIND: u8>(
    src: v128,
    dst0: v128,
    dst1: v128,
) -> (v128, v128) {
    let a = i16x8_shuffle::<3, 3, 3, 3, 7, 7, 7, 7>(src, src);
    if KIND <= FIXED_SRC_ALPHA_ONE_ALPHA {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA {
            fixed_alpha_lanes(src, 255)
        } else {
            src
        };
        let sa = i16x8_mul(s, a);
        (
            fp_div255_v128(i16x8_add(sa, i16x8_mul(dst0, inv))),
            fp_div255_v128(i16x8_add(sa, i16x8_mul(dst1, inv))),
        )
    } else if KIND == FIXED_PREMULT {
        let inv = i16x8_sub(i16x8_splat(255), a);
        let max = i16x8_splat(255);
        let d0 = fp_div255_v128(i16x8_mul(dst0, inv));
        let d1 = fp_div255_v128(i16x8_mul(dst1, inv));
        (
            u16x8_min(i16x8_add(src, d0), max),
            u16x8_min(i16x8_add(src, d1), max),
        )
    } else {
        let s = if KIND == FIXED_SRC_ALPHA_ONE_ALPHA_ONE {
            fixed_alpha_lanes(src, 255)
        } else if KIND == FIXED_SRC_ALPHA_ONE_KEEP {
            fixed_alpha_lanes(src, 0)
        } else {
            src
        };
        let term = fp_div255_v128(i16x8_mul(s, a));
        let max = i16x8_splat(255);
        (
            u16x8_min(i16x8_add(term, dst0), max),
            u16x8_min(i16x8_add(term, dst1), max),
        )
    }
}

/// Blends two RGBA8 pixels at once in one `u16x8` vector, specialized on the family code.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_pair_u16_const<const KIND: u8>(src: v128, dst: v128) -> v128 {
    blend_fixed_pair_u16_both::<KIND>(src, dst, dst).0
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

/// Blends two RGBA8 pixels in one `u16x8` vector: const-specialized for the hot families
/// and runtime-matched when `KIND == 0xFF` shares one loop across every cold family.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_pair_for<const KIND: u8>(fixed: BlendFixedKind, src: v128, dst: v128) -> v128 {
    if KIND == 0xFF {
        blend_fixed_pair_u16(fixed, src, dst)
    } else {
        blend_fixed_pair_u16_const::<KIND>(src, dst)
    }
}

/// Runtime-matched variant of `blend_fixed_pair_u16_both` for the shared VRS row loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn blend_fixed_pair_u16_both_kind(
    fixed: BlendFixedKind,
    src: v128,
    dst0: v128,
    dst1: v128,
) -> (v128, v128) {
    match fixed {
        BlendFixedKind::SrcAlpha { alpha_one: false } => {
            blend_fixed_pair_u16_both::<FIXED_SRC_ALPHA>(src, dst0, dst1)
        }
        BlendFixedKind::SrcAlpha { alpha_one: true } => {
            blend_fixed_pair_u16_both::<FIXED_SRC_ALPHA_ONE_ALPHA>(src, dst0, dst1)
        }
        BlendFixedKind::Premult => blend_fixed_pair_u16_both::<FIXED_PREMULT>(src, dst0, dst1),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        } => blend_fixed_pair_u16_both::<FIXED_SRC_ALPHA_ONE>(src, dst0, dst1),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        } => blend_fixed_pair_u16_both::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(src, dst0, dst1),
        BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        } => blend_fixed_pair_u16_both::<FIXED_SRC_ALPHA_ONE_KEEP>(src, dst0, dst1),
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

/// Packs four in-unit channel quads into one RGBA8 quad vector, one pixel per 32-bit lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_fixed_src_v128(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> v128 {
    v128_or(
        v128_or(pack_u8_lanes_unit(sr), i32x4_shl(pack_u8_lanes_unit(sg), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes_unit(sb), 16),
            i32x4_shl(pack_u8_lanes_unit(sa), 24),
        ),
    )
}

/// Exact `ONE`/`ONE` cached blend for a quad whose source channels all lie in `0..=1`.
/// For an in-unit channel, `pack_u8(f + d / 255)` equals `pack_u8(f).saturating_add(d)`,
/// so all four pixels blend with one saturating byte add.
#[inline(always)]
pub(super) fn blend_one_one_quad(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let packed = pack_fixed_src_v128(sr, sg, sb, sa);
        let top =
            u64::from(u32::from_le_bytes(dst[0])) | (u64::from(u32::from_le_bytes(dst[1])) << 32);
        let bot =
            u64::from(u32::from_le_bytes(dst[2])) | (u64::from(u32::from_le_bytes(dst[3])) << 32);
        let out = u8x16_add_sat(packed, u64x2(top, bot));
        [
            (i32x4_extract_lane::<0>(out) as u32).to_le_bytes(),
            (i32x4_extract_lane::<1>(out) as u32).to_le_bytes(),
            (i32x4_extract_lane::<2>(out) as u32).to_le_bytes(),
            (i32x4_extract_lane::<3>(out) as u32).to_le_bytes(),
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let rs = sr.to_f32s();
        let gs = sg.to_f32s();
        let bs = sb.to_f32s();
        let as_ = sa.to_f32s();
        core::array::from_fn(|i| {
            let src = [
                pack_u8(rs[i]),
                pack_u8(gs[i]),
                pack_u8(bs[i]),
                pack_u8(as_[i]),
            ];
            core::array::from_fn(|c| src[c].saturating_add(dst[i][c]))
        })
    }
}

/// Loads a quad's destination pixels as one `u64x2`, using row pairs when it is full.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn quad_dst_words(cache: &TileCache, at0: usize, at2: usize, full: bool) -> v128 {
    if full {
        return u64x2(
            read_color_row_pair(cache, at0 * 4),
            read_color_row_pair(cache, at2 * 4),
        );
    }
    let at1 = (at0 + 1) & TILE_MASK;
    let at3 = (at2 + 1) & TILE_MASK;
    u64x2(
        u64::from(u32::from_le_bytes(cache.color[at0]))
            | (u64::from(u32::from_le_bytes(cache.color[at1])) << 32),
        u64::from(u32::from_le_bytes(cache.color[at2]))
            | (u64::from(u32::from_le_bytes(cache.color[at3])) << 32),
    )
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
    let packed = pack_fixed_src_v128(sr, sg, sb, sa);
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

/// Reads two adjacent RGBA8 pixels from the tile cache starting at byte offset `b`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn read_color_row_pair(cache: &TileCache, b: usize) -> u64 {
    let bytes = cache.color.as_flattened();
    let pair: &[u8; 8] = bytes[b..b + 8].try_into().unwrap();
    u64::from_le_bytes(*pair)
}

/// Writes two adjacent RGBA8 pixels to the tile cache starting at byte offset `b`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn write_color_row_pair(cache: &mut TileCache, b: usize, word: u64) {
    let bytes = cache.color.as_flattened_mut();
    bytes[b..b + 8].copy_from_slice(&word.to_le_bytes());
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
    if kind == BlendFastKind::OneOne {
        return Some(blend_one_one_quad(sr, sg, sb, sa, dst));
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

/// Blends one cached quad from the source lanes, stores its live pixels, and returns dirty
/// rows. `KIND` is a fixed-point family code or `BLEND_QUAD_ONE_ONE`; `0xFF` reads the
/// family from the runtime `kind` so every cold family shares one loop.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_quad_store<const KIND: u8>(
    kind: BlendFastKind,
    fixed: bool,
    cache: &mut TileCache,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    idx: usize,
    qm: u32,
    alpha_or: u32,
    alpha_pair: u64,
) -> u32 {
    let at0 = idx;
    let at1 = (idx + 1) & TILE_MASK;
    let at2 = (idx + TILE_STRIDE) & TILE_MASK;
    let at3 = (idx + TILE_STRIDE + 1) & TILE_MASK;
    let [p0, p1, p2, p3] = {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let one_one = if KIND == 0xFF {
                kind == BlendFastKind::OneOne
            } else {
                KIND == BLEND_QUAD_ONE_ONE
            };
            let fixed_kind = if KIND == 0xFF {
                if fixed {
                    blend_fixed_kind(kind)
                } else {
                    None
                }
            } else if fixed && KIND != BLEND_QUAD_ONE_ONE {
                Some(fixed_kind_from_code(KIND))
            } else {
                None
            };
            let b0 = at0 * 4;
            let b2 = at2 * 4;
            let full = qm == 0xF && b0 + 8 <= TILE_PIXELS * 4 && b2 + 8 <= TILE_PIXELS * 4;
            let in_unit = src_lanes_in_unit(sr, sg, sb, sa);
            let blended = if one_one && in_unit {
                let dst = quad_dst_words(cache, at0, at2, full);
                Some(u8x16_add_sat(pack_fixed_src_v128(sr, sg, sb, sa), dst))
            } else if let (Some(fk), true) = (fixed_kind, in_unit) {
                let packed = pack_fixed_src_v128(sr, sg, sb, sa);
                let dst = quad_dst_words(cache, at0, at2, full);
                let out01 = blend_fixed_pair_for::<KIND>(
                    fk,
                    u16x8_extend_low_u8x16(packed),
                    u16x8_extend_low_u8x16(dst),
                );
                let out23 = blend_fixed_pair_for::<KIND>(
                    fk,
                    u16x8_extend_high_u8x16(packed),
                    u16x8_extend_high_u8x16(dst),
                );
                Some(u8x16_narrow_i16x8(out01, out23))
            } else {
                None
            };
            if let Some(out) = blended {
                if full {
                    let top_out = (i64x2_extract_lane::<0>(out) as u64) | alpha_pair;
                    let bot_out = (i64x2_extract_lane::<1>(out) as u64) | alpha_pair;
                    write_color_row_pair(cache, b0, top_out);
                    write_color_row_pair(cache, b2, bot_out);
                    return row_mask(at0) | row_mask(at2);
                }
                [
                    (i32x4_extract_lane::<0>(out) as u32).to_le_bytes(),
                    (i32x4_extract_lane::<1>(out) as u32).to_le_bytes(),
                    (i32x4_extract_lane::<2>(out) as u32).to_le_bytes(),
                    (i32x4_extract_lane::<3>(out) as u32).to_le_bytes(),
                ]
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
            let _ = (fixed, KIND, sr, sg, sb, sa, alpha_pair);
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

/// Runtime-indexed depth-free blend loop for the tile cache. `KIND` is a fixed-point
/// family code or `BLEND_QUAD_ONE_ONE`; `0xFF` takes the family from the runtime `kind`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_nodepth_loop<const KIND: u8>(
    batch: &Batch,
    cache: &mut TileCache,
    tile: Rect,
    write_mask: u32,
    kind: BlendFastKind,
    fixed: bool,
    alpha_or: u32,
    _write_depth: bool,
    _func: CompareFunc,
) {
    let mut dirty_c = 0u32;
    let alpha_pair = (u64::from(alpha_or) << 32) | u64::from(alpha_or);
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let qm = (write_mask >> (ql * 4)) & 0xF;
        if qm != 0 {
            let px0 = batch.qx[ql];
            let py0 = batch.qy[ql];
            let idx = (((py0 - tile.y) * TILE_STRIDE as i32 + (px0 - tile.x)) as usize) & TILE_MASK;
            dirty_c |= blend_cached_quad_store::<KIND>(
                kind,
                fixed,
                cache,
                batch.outs[0][0].0[ql],
                batch.outs[0][1].0[ql],
                batch.outs[0][2].0[ql],
                batch.outs[0][3].0[ql],
                idx,
                qm,
                alpha_or,
                alpha_pair,
            );
        }
    }
    cache.dirty_color |= dirty_c;
}

/// Runtime-indexed depth-tested blend loop for the tile cache.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_depth_loop<const KIND: u8>(
    batch: &Batch,
    cache: &mut TileCache,
    tile: Rect,
    write_mask: u32,
    kind: BlendFastKind,
    fixed: bool,
    alpha_or: u32,
    write_depth: bool,
    func: CompareFunc,
) {
    let mut dirty_c = 0u32;
    let mut dirty_d = 0u32;
    let alpha_pair = (u64::from(alpha_or) << 32) | u64::from(alpha_or);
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
                dirty_c |= blend_cached_quad_store::<KIND>(
                    kind,
                    fixed,
                    cache,
                    batch.outs[0][0].0[ql],
                    batch.outs[0][1].0[ql],
                    batch.outs[0][2].0[ql],
                    batch.outs[0][3].0[ql],
                    idx,
                    qm,
                    alpha_or,
                    alpha_pair,
                );
            }
        }
    }
    cache.dirty_color |= dirty_c;
    cache.dirty_depth |= dirty_d;
}

/// Runtime-indexed blend loop dispatch: `0` skips depth entirely, `1` tests depth.
pub(super) type BlendCachedLoopFn = for<'a, 'b> fn(
    &'a Batch,
    &'b mut TileCache,
    Rect,
    u32,
    BlendFastKind,
    bool,
    u32,
    bool,
    CompareFunc,
);

impl<'a> Raster<'a> {
    /// Runtime-indexed blend flush dispatch so the two hottest fixed-point families keep
    /// their own compact, monomorphic quad loop and every other path shares one loop.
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
        // With no depth write the batch cannot change depth, so the caller's early-Z
        // mask is final and the depth loop's re-test is redundant. Only a draw that
        // writes depth re-tests in quad order.
        let depth_loop = depth_test && write_depth;
        // The two hottest fixed-point families keep a monomorphic, depth-free loop; the
        // cold families, depth re-tests, and generic path share one runtime-kind loop.
        if FIXED && !depth_loop && (KIND == FIXED_SRC_ALPHA || KIND == FIXED_PREMULT) {
            blend_cached_nodepth_loop::<KIND>(
                batch,
                cache,
                tile,
                write_mask,
                kind,
                true,
                alpha_or,
                write_depth,
                func,
            );
            return;
        }
        let table: [BlendCachedLoopFn; 2] = [
            blend_cached_nodepth_loop::<0xFF>,
            blend_cached_depth_loop::<0xFF>,
        ];
        table[usize::from(depth_loop)](
            batch,
            cache,
            tile,
            write_mask,
            kind,
            FIXED,
            alpha_or,
            write_depth,
            func,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_cache() -> TileCache {
        let mut cache = TileCache::default();
        for (i, px) in cache.color.iter_mut().enumerate() {
            let n = i as u8;
            *px = [
                n.wrapping_mul(7).wrapping_add(3),
                n.wrapping_mul(13).wrapping_add(5),
                n.wrapping_mul(29).wrapping_add(11),
                n.wrapping_mul(17).wrapping_add(19),
            ];
        }
        cache
    }

    fn channels(pixels: [[f32; 4]; 4]) -> [Lane4; 4] {
        core::array::from_fn(|c| {
            Lane4::from_f32s(pixels[0][c], pixels[1][c], pixels[2][c], pixels[3][c])
        })
    }

    fn expected_blend<const FIXED: bool>(
        fast_kind: BlendFastKind,
        fixed_kind: BlendFixedKind,
        ch: [Lane4; 4],
        dst: [[u8; 4]; 4],
    ) -> [[u8; 4]; 4] {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            if FIXED && src_lanes_in_unit(ch[0], ch[1], ch[2], ch[3]) {
                let r = ch[0].to_f32s();
                let g = ch[1].to_f32s();
                let b = ch[2].to_f32s();
                let a = ch[3].to_f32s();
                return core::array::from_fn(|i| {
                    let src = [pack_u8(r[i]), pack_u8(g[i]), pack_u8(b[i]), pack_u8(a[i])];
                    blend_fixed_pixel(fixed_kind, src, dst[i])
                });
            }
        }
        let _ = (FIXED, fixed_kind);
        blend_cached_float_quad(fast_kind, ch[0], ch[1], ch[2], ch[3], dst)
    }

    fn quad_ats(tile: Rect, qx: i32, qy: i32) -> [usize; 4] {
        let idx = (((qy - tile.y) * TILE_STRIDE as i32 + (qx - tile.x)) as usize) & TILE_MASK;
        [
            idx,
            (idx + 1) & TILE_MASK,
            (idx + TILE_STRIDE) & TILE_MASK,
            (idx + TILE_STRIDE + 1) & TILE_MASK,
        ]
    }

    fn expected_dirty(ats: [usize; 4], mask: u32) -> u32 {
        if mask == 0xF {
            row_mask(ats[0]) | row_mask(ats[2])
        } else {
            let mut dirty = 0u32;
            for (i, &at) in ats.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    dirty |= row_mask(at);
                }
            }
            dirty
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_loop_case<const FIXED: bool, const KIND: u8>(
        fast_kind: BlendFastKind,
        fixed_kind: BlendFixedKind,
        tile: Rect,
        qx: i32,
        qy: i32,
        mask: u32,
        src_pixels: [[f32; 4]; 4],
        alpha_or: u32,
    ) {
        let mut batch = Batch {
            quads: 1,
            ..Default::default()
        };
        batch.qx[0] = qx;
        batch.qy[0] = qy;
        let ch = channels(src_pixels);
        for (c, lane) in ch.iter().enumerate() {
            batch.outs[0][c].0[0] = *lane;
        }
        let mut cache = base_cache();
        let before = cache.color;
        blend_cached_nodepth_loop::<KIND>(
            &batch,
            &mut cache,
            tile,
            mask,
            fast_kind,
            FIXED,
            alpha_or,
            false,
            CompareFunc::Always,
        );
        let ats = quad_ats(tile, qx, qy);
        let dst = [
            before[ats[0]],
            before[ats[1]],
            before[ats[2]],
            before[ats[3]],
        ];
        let blended = expected_blend::<FIXED>(fast_kind, fixed_kind, ch, dst);
        let mut expected = before;
        if mask == 0xF {
            for (i, &at) in ats.iter().enumerate() {
                expected[at] = or_packed_px(blended[i], alpha_or);
            }
        } else {
            for (i, &at) in ats.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    expected[at] = or_packed_px(blended[i], alpha_or);
                }
            }
        }
        assert_eq!(
            cache.color, expected,
            "tile={tile:?} q=({qx},{qy}) mask={mask:#x}"
        );
        assert_eq!(
            cache.dirty_color,
            expected_dirty(ats, mask),
            "dirty tile={tile:?} q=({qx},{qy}) mask={mask:#x}"
        );
    }

    fn run_all_kinds(
        tile: Rect,
        qx: i32,
        qy: i32,
        mask: u32,
        src_pixels: [[f32; 4]; 4],
        alpha_or: u32,
    ) {
        let src_alpha = BlendFastKind::SrcAlpha { alpha_one: false };
        let src_alpha_one = BlendFastKind::SrcAlpha { alpha_one: true };
        check_loop_case::<false, FIXED_SRC_ALPHA>(
            src_alpha,
            BlendFixedKind::SrcAlpha { alpha_one: false },
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false, FIXED_SRC_ALPHA_ONE_ALPHA>(
            src_alpha_one,
            BlendFixedKind::SrcAlpha { alpha_one: true },
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false, FIXED_PREMULT>(
            BlendFastKind::Premult,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true, FIXED_SRC_ALPHA>(
            src_alpha,
            BlendFixedKind::SrcAlpha { alpha_one: false },
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true, FIXED_SRC_ALPHA_ONE_ALPHA>(
            src_alpha_one,
            BlendFixedKind::SrcAlpha { alpha_one: true },
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true, FIXED_PREMULT>(
            BlendFastKind::Premult,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false, BLEND_QUAD_ONE_ONE>(
            BlendFastKind::OneOne,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
    }

    fn source_sets() -> [[[f32; 4]; 4]; 4] {
        [
            [
                [0.25, 0.5, 0.75, 0.0],
                [0.0, 1.0, 0.5, 1.0],
                [0.8, 0.1, 0.2, 0.5],
                [1.0, 0.0, 0.3, 1.0 / 255.0],
            ],
            [[0.0, 0.0, 0.0, 0.0]; 4],
            [
                [0.2, 0.4, 0.6, 1.0],
                [0.9, 0.1, 0.8, 1.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ],
            [
                [0.2, 0.3, 0.4, 0.0],
                [0.7, 0.6, 0.5, 0.0],
                [0.1, 0.9, 0.2, 0.0],
                [0.4, 0.8, 0.6, 0.0],
            ],
        ]
    }

    #[test]
    fn cached_nodepth_loop_full_quad_matches_reference_at_tile_edges() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let positions = [
            (0, 0),
            (2, 4),
            (30, 30),
            (31, 30),
            (30, 31),
            (31, 31),
            (0, 31),
            (-1, 0),
            (0, -1),
        ];
        for (pi, &(qx, qy)) in positions.iter().enumerate() {
            for (si, src) in source_sets().into_iter().enumerate() {
                let alpha_or = if (pi + si) & 1 == 0 { 0 } else { 0xFF00_0000 };
                run_all_kinds(tile, qx, qy, 0xF, src, alpha_or);
            }
        }
    }

    #[test]
    fn cached_nodepth_loop_partial_masks_match_reference() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        for mask in 0..=0xE {
            for (qx, qy) in [(2, 4), (30, 30), (31, 30), (30, 31), (31, 31)] {
                run_all_kinds(tile, qx, qy, mask, src, 0);
            }
        }
        run_all_kinds(tile, 2, 4, 0, src, 0xFF00_0000);
    }

    #[test]
    fn cached_nodepth_loop_tile_offset_matches_reference() {
        let tile = Rect {
            x: 32,
            y: 64,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        for (qx, qy) in [(34, 66), (62, 94), (63, 95), (32, 95), (31, 64)] {
            for mask in [0x1, 0x5, 0xA, 0xF] {
                run_all_kinds(tile, qx, qy, mask, src, 0);
            }
        }
    }

    #[test]
    fn cached_nodepth_loop_batch_slots_match_reference() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        let positions = [(2, 2), (10, 6), (20, 12), (28, 28)];
        let masks = [0xFu32, 0x5, 0xA, 0x3];
        let mut batch = Batch {
            quads: positions.len(),
            ..Default::default()
        };
        let ch = channels(src);
        for (ql, &(qx, qy)) in positions.iter().enumerate() {
            batch.qx[ql] = qx;
            batch.qy[ql] = qy;
            for (c, lane) in ch.iter().enumerate() {
                batch.outs[0][c].0[ql] = *lane;
            }
        }
        let write_mask = masks
            .iter()
            .enumerate()
            .fold(0u32, |acc, (ql, &m)| acc | (m << (ql * 4)));
        let cases = [
            (
                false,
                BlendFastKind::SrcAlpha { alpha_one: false },
                BlendFixedKind::SrcAlpha { alpha_one: false },
            ),
            (true, BlendFastKind::Premult, BlendFixedKind::Premult),
            (false, BlendFastKind::OneOne, BlendFixedKind::Premult),
        ];
        for (fixed, fast_kind, fixed_kind) in cases {
            let mut cache = base_cache();
            let before = cache.color;
            match (fixed, fast_kind) {
                (true, BlendFastKind::Premult) => {
                    blend_cached_nodepth_loop::<FIXED_PREMULT>(
                        &batch,
                        &mut cache,
                        tile,
                        write_mask,
                        fast_kind,
                        true,
                        0,
                        false,
                        CompareFunc::Always,
                    );
                }
                (false, BlendFastKind::OneOne) => {
                    blend_cached_nodepth_loop::<BLEND_QUAD_ONE_ONE>(
                        &batch,
                        &mut cache,
                        tile,
                        write_mask,
                        fast_kind,
                        false,
                        0,
                        false,
                        CompareFunc::Always,
                    );
                }
                _ => {
                    blend_cached_nodepth_loop::<FIXED_SRC_ALPHA>(
                        &batch,
                        &mut cache,
                        tile,
                        write_mask,
                        fast_kind,
                        false,
                        0,
                        false,
                        CompareFunc::Always,
                    );
                }
            }
            let mut expected = before;
            let mut dirty = 0u32;
            for (ql, &(qx, qy)) in positions.iter().enumerate() {
                let ats = quad_ats(tile, qx, qy);
                let dst = [
                    before[ats[0]],
                    before[ats[1]],
                    before[ats[2]],
                    before[ats[3]],
                ];
                let blended = if fixed {
                    expected_blend::<true>(fast_kind, fixed_kind, ch, dst)
                } else {
                    expected_blend::<false>(fast_kind, fixed_kind, ch, dst)
                };
                let mask = masks[ql];
                for (i, &at) in ats.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        expected[at] = or_packed_px(blended[i], 0);
                    }
                }
                dirty |= expected_dirty(ats, mask);
            }
            assert_eq!(cache.color, expected, "fixed={fixed} kind={fast_kind:?}");
            assert_eq!(cache.dirty_color, dirty, "fixed={fixed} kind={fast_kind:?}");
        }
    }
}
