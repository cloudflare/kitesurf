// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Rounds a normalized channel to 8 bits exactly like `ColorPlane::write_rgba`.
#[inline(always)]
pub(super) fn pack_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Correctly rounded `x / 255` for the `0..=255` destination bytes, with no divider: `1/255`
/// is not representable, so the reciprocal multiply is corrected by its exact residual, and
/// the two fused multiply-adds land on the same f32 as `x / 255.0` for every byte value.
#[cfg(not(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
)))]
#[inline(always)]
pub(super) fn div_255(x: Lane4) -> Lane4 {
    let recip = Lane4::splat_f32(1.0 / 255.0);
    let approx = x.mul(recip);
    let residual = approx.neg_mul_add(Lane4::splat_f32(255.0), x);
    residual.mul_add(recip, approx)
}

/// Without `+relaxed-simd` there is no fused multiply-add, so the residual is not exact and
/// the divider is the only correctly rounded form.
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    not(target_feature = "relaxed-simd")
))]
#[inline(always)]
pub(super) fn div_255(x: Lane4) -> Lane4 {
    x.div(Lane4::splat_f32(255.0))
}

/// The lane the bounded trunc is allowed to see: `pack_u8`'s clamp with NaN mapped to 0 by
/// an explicit select, because `pmin`/`pmax` may keep either operand for a NaN (V8 keeps the
/// NaN in both orders, the host fallback the first). Only `+relaxed-simd` needs it; the
/// saturating trunc handles NaN and both infinities by itself.
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
#[inline(always)]
pub(super) fn clamp_u8_lanes(v: Lane4) -> Lane4 {
    let c = Lane4::select(v.ne(v), Lane4::zero(), v);
    c.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
}

/// Four channels as the `0..=255` integers `pack_u8` produces, NaN and the infinities
/// included. Under `+relaxed-simd` the clamp above keeps the bounded trunc exact, and its
/// product lands in `0.5..=255.5`; without it the saturating trunc needs no clamp at all.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_u8_lanes(v: Lane4) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    let v = clamp_u8_lanes(v);
    let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
    crate::math::trunc_i32_bounded_v128(scaled.0)
}

/// One RGBA pixel from four channels; `pack_u8` on the host, one bounded trunc on wasm.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_u8x4(c: [f32; 4]) -> [u8; 4] {
    let i32s = pack_u8_lanes(Lane4::from_f32s(c[0], c[1], c[2], c[3]));
    #[cfg(target_feature = "relaxed-simd")]
    {
        let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i32s, i32s);
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes()
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        let i16s = i16x8_narrow_i32x4(i32s, i32s);
        let u8s = u8x16_narrow_i16x8(i16s, i16s);
        (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
    }
}

/// One RGBA pixel from four channels; `pack_u8` on the host, one bounded trunc on wasm.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_u8x4(c: [f32; 4]) -> [u8; 4] {
    [pack_u8(c[0]), pack_u8(c[1]), pack_u8(c[2]), pack_u8(c[3])]
}

/// Scalar-channel variant of `pack_u8x4`, with no array argument at the call site.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_u8x4_scalar(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    let i32s = pack_u8_lanes(Lane4::from_f32s(r, g, b, a));
    #[cfg(target_feature = "relaxed-simd")]
    {
        let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i32s, i32s);
        (i32x4_extract_lane::<0>(bytes) as u32).to_le_bytes()
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        let i16s = i16x8_narrow_i32x4(i32s, i32s);
        let u8s = u8x16_narrow_i16x8(i16s, i16s);
        (i32x4_extract_lane::<0>(u8s) as u32).to_le_bytes()
    }
}

/// Scalar-channel variant of `pack_u8x4`, with no array argument at the call site.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_u8x4_scalar(r: f32, g: f32, b: f32, a: f32) -> [u8; 4] {
    [pack_u8(r), pack_u8(g), pack_u8(b), pack_u8(a)]
}

/// Four SOA channel quads as interleaved RGBA8 pixels `[TL, TR, BL, BR]`, bit-identical to
/// `Lane4::pack_rgba8_quad` but on the bounded trunc: four one-op conversions per quad on
/// `+relaxed-simd`, where the saturating form costs six ops per channel.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_rgba8_quad(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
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
    [
        (i32x4_extract_lane::<0>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(px) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(px) as u32).to_le_bytes(),
    ]
}

/// Four SOA channel quads as packed RGBA8 words with `alpha_or` forced into each word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_or_words(
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
    alpha_or: u32,
) -> [u32; 4] {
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
    let px = v128_or(px, i32x4_splat(alpha_or as i32));
    [
        i32x4_extract_lane::<0>(px) as u32,
        i32x4_extract_lane::<1>(px) as u32,
        i32x4_extract_lane::<2>(px) as u32,
        i32x4_extract_lane::<3>(px) as u32,
    ]
}

/// Four SOA channel quads as packed RGBA8 words with `alpha_or` forced into each word.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_or_words(
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
    alpha_or: u32,
) -> [u32; 4] {
    let [p0, p1, p2, p3] = pack_rgba8_quad(r, g, b, a);
    [
        u32::from_le_bytes(or_packed_px(p0, alpha_or)),
        u32::from_le_bytes(or_packed_px(p1, alpha_or)),
        u32::from_le_bytes(or_packed_px(p2, alpha_or)),
        u32::from_le_bytes(or_packed_px(p3, alpha_or)),
    ]
}

/// Four SOA channel quads as interleaved RGBA8 pixels with `alpha_or` forced into each word.
#[inline(always)]
pub(super) fn pack_rgba8_quad_or(
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
    alpha_or: u32,
) -> [[u8; 4]; 4] {
    let w = pack_rgba8_quad_or_words(r, g, b, a, alpha_or);
    [
        w[0].to_le_bytes(),
        w[1].to_le_bytes(),
        w[2].to_le_bytes(),
        w[3].to_le_bytes(),
    ]
}

/// Four SOA channel quads as interleaved RGBA8 pixels; `pack_u8` on the host.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_u8_lane4(v: Lane4) -> [u8; 4] {
    let a = v.to_f32s();
    [pack_u8(a[0]), pack_u8(a[1]), pack_u8(a[2]), pack_u8(a[3])]
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
pub(super) fn pack_rgba8_quad(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    let (r, g, b, a) = (
        pack_u8_lane4(r),
        pack_u8_lane4(g),
        pack_u8_lane4(b),
        pack_u8_lane4(a),
    );
    [
        [r[0], g[0], b[0], a[0]],
        [r[1], g[1], b[1], a[1]],
        [r[2], g[2], b[2], a[2]],
        [r[3], g[3], b[3], a[3]],
    ]
}

/// Opaque alpha for an `alpha: false` buffer; the other channels pass through unchanged.
#[inline(always)]
pub(super) fn force_alpha(rgba: [f32; 4], force: bool) -> [f32; 4] {
    if force {
        [rgba[0], rgba[1], rgba[2], 1.0]
    } else {
        rgba
    }
}

/// Packed `px | 0xFF00_0000`: the RGBA8 alpha byte becomes 255.
#[inline(always)]
pub(super) fn force_alpha_packed(px: [u8; 4], force: bool) -> [u8; 4] {
    if force {
        [px[0], px[1], px[2], 255]
    } else {
        px
    }
}

/// An `alpha: false` buffer has no alpha channel, so `COLOR_WRITEMASK` cannot suppress it.
#[inline(always)]
pub(super) fn force_alpha_mask(mask: [bool; 4], force: bool) -> [bool; 4] {
    if force {
        [mask[0], mask[1], mask[2], true]
    } else {
        mask
    }
}

/// ORs `alpha_or` (`0` or `0xFF00_0000`) into one packed RGBA8 pixel, so a forced
/// opaque alpha is one branchless OR per pixel rather than a per-quad select.
#[inline(always)]
pub(super) fn or_packed_px(px: [u8; 4], alpha_or: u32) -> [u8; 4] {
    (u32::from_le_bytes(px) | alpha_or).to_le_bytes()
}
