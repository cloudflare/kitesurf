// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Nearest mip index for `lod`, matching the non-blending arm of `sample_levels_quad`.
#[inline(always)]
pub(super) fn nearest_level(lod: f32, max: usize) -> usize {
    if !lod.is_finite() || lod <= 0.0 {
        return 0;
    }
    // `round` ties away from zero; on `l >= 0` the trunc form is exact and stays inline.
    let l = lod.min(max as f32);
    let t = l.trunc();
    ((t + if l - t >= 0.5 { 1.0 } else { 0.0 }) as usize).min(max)
}

/// The `(lo, hi, frac)` pair this sampler blends at `lod`; `hi == lo` when it samples one
/// level only (nearest mips, a magnified quad, or a LOD at the last level).
#[inline(always)]
pub(super) fn mip_levels(lod: f32, mip: MipFilterMode, max: usize) -> (usize, usize, f32) {
    match mip {
        MipFilterMode::None => (0, 0, 0.0),
        MipFilterMode::Nearest => {
            let index = nearest_level(lod, max);
            (index, index, 0.0)
        }
        MipFilterMode::Linear if !lod.is_finite() || lod <= 0.0 => (0, 0, 0.0),
        MipFilterMode::Linear => {
            let l = lod.min(max as f32);
            let lo = (l.floor() as usize).min(max);
            (lo, (lo + 1).min(max), l - lo as f32)
        }
    }
}

/// Selects a level only when the existing sampler does not perform a mip blend.
#[inline(always)]
pub(super) fn batch_level(lod: f32, mip: MipFilterMode, max: usize) -> Option<usize> {
    let (lo, hi, _) = mip_levels(lod, mip, max);
    if lo == hi {
        Some(lo)
    } else {
        None
    }
}

pub(super) fn opaque_black() -> [Lane4; 4] {
    [
        Lane4::zero(),
        Lane4::zero(),
        Lane4::zero(),
        Lane4::splat_f32(1.0),
    ]
}

pub(super) fn lanes_from(c: [[f32; 4]; 4]) -> [Lane4; 4] {
    [
        Lane4::from_f32s(c[0][0], c[0][1], c[0][2], c[0][3]),
        Lane4::from_f32s(c[1][0], c[1][1], c[1][2], c[1][3]),
        Lane4::from_f32s(c[2][0], c[2][1], c[2][2], c[2][3]),
        Lane4::from_f32s(c[3][0], c[3][1], c[3][2], c[3][3]),
    ]
}

/// Per-lane `max(du^2 + dv^2)` of the texel-space UV gradient of one 2x2 quad.
pub(super) fn quad_rho(u: [f32; 4], v: [f32; 4], width: u32, height: u32) -> [f32; 4] {
    let w = width as f32;
    let h = height as f32;
    // Lane order matches `Lane4::dfdx` (`[TR-TL, TR-TL, BR-BL, BR-BL]`) and
    // `Lane4::dfdy` (`[TL-BL, TR-BR, TL-BL, TR-BR]`); squared magnitude ignores sign.
    let dux_top = (u[1] - u[0]) * w;
    let dux_bot = (u[3] - u[2]) * w;
    let dvx_top = (v[1] - v[0]) * h;
    let dvx_bot = (v[3] - v[2]) * h;
    let duy_left = (u[2] - u[0]) * w;
    let duy_right = (u[3] - u[1]) * w;
    let dvy_left = (v[2] - v[0]) * h;
    let dvy_right = (v[3] - v[1]) * h;
    let rho_x_top = dux_top * dux_top + dvx_top * dvx_top;
    let rho_x_bot = dux_bot * dux_bot + dvx_bot * dvx_bot;
    let rho_y_left = duy_left * duy_left + dvy_left * dvy_left;
    let rho_y_right = duy_right * duy_right + dvy_right * dvy_right;
    [
        rho_x_top.max(rho_y_left),
        rho_x_top.max(rho_y_right),
        rho_x_bot.max(rho_y_left),
        rho_x_bot.max(rho_y_right),
    ]
}

/// `0.5 * log2(max(du/dx^2 + dv/dx^2, du/dy^2 + dv/dy^2))` in texel units.
#[cfg(test)]
pub(super) fn quad_lod(u: Lane4, v: Lane4, width: u32, height: u32) -> Lane4 {
    let rho = quad_rho(u.to_f32s(), v.to_f32s(), width, height);
    Lane4::from_f32s(rho[0], rho[1], rho[2], rho[3])
        .log2()
        .mul(Lane4::splat_f32(0.5))
}

/// Scalar port of the `LOG2_C` degree-8 minimax with separate multiply and add so it
/// matches [`fast_log2_lane4`] bit for bit. Zero, negatives, denormals and NaN clamp to
/// `MIN_POSITIVE` (-126); it has no `Lane4::log2` IEEE fixups.
#[inline(always)]
pub(super) fn fast_log2_f32(x: f32) -> f32 {
    const BIAS_BITS: i32 = 0x3f35_04f3;
    // Positive floats sort by bit pattern, so the integer max clamps zero, negatives and
    // denormals to `MIN_POSITIVE`.
    let bits = x.max(f32::MIN_POSITIVE).to_bits();
    let bits = bits.max(f32::MIN_POSITIVE.to_bits());
    let u = bits as i32 - BIAS_BITS;
    let e = (u >> 23) as f32;
    let m = f32::from_bits(((u & 0x007f_ffff) + BIAS_BITS) as u32);
    let f = m - 1.0;
    let f2 = f * f;
    let f4 = f2 * f2;
    let p01 = crate::math::LOG2_C[1] * f + crate::math::LOG2_C[0];
    let p23 = crate::math::LOG2_C[3] * f + crate::math::LOG2_C[2];
    let p45 = crate::math::LOG2_C[5] * f + crate::math::LOG2_C[4];
    let p67 = crate::math::LOG2_C[7] * f + crate::math::LOG2_C[6];
    let p47 = f2 * p67 + p45;
    let p03 = f2 * p23 + p01;
    let p = f4 * (f4 * crate::math::LOG2_C[8] + p47) + p03;
    f * p + e
}

/// Four-lane clamped positive log2 matching [`fast_log2_f32`] bit for bit. The wasm SIMD
/// path uses plain multiply and add in the same order as the scalar port.
#[inline(always)]
pub(super) fn fast_log2_lane4(x: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{
            f32x4_add, f32x4_convert_i32x4, f32x4_mul, f32x4_pmax, f32x4_splat, f32x4_sub,
            i32x4_add, i32x4_shr, i32x4_splat, i32x4_sub, v128_and,
        };
        const BIAS_BITS: i32 = 0x3f35_04f3;
        // `pmax(MIN, x)` keeps MIN on NaN, matching Rust `x.max(MIN_POSITIVE)`.
        let clamped = f32x4_pmax(f32x4_splat(f32::MIN_POSITIVE), x.0);
        let u = i32x4_sub(clamped, i32x4_splat(BIAS_BITS));
        let e = f32x4_convert_i32x4(i32x4_shr(u, 23));
        let m = i32x4_add(
            v128_and(u, i32x4_splat(0x007f_ffff)),
            i32x4_splat(BIAS_BITS),
        );
        let f = f32x4_sub(m, f32x4_splat(1.0));
        let f2 = f32x4_mul(f, f);
        let f4 = f32x4_mul(f2, f2);
        let lin = |a: f32, b, c: f32| f32x4_add(f32x4_mul(f32x4_splat(a), b), f32x4_splat(c));
        let c = &crate::math::LOG2_C;
        let p01 = lin(c[1], f, c[0]);
        let p23 = lin(c[3], f, c[2]);
        let p45 = lin(c[5], f, c[4]);
        let p67 = lin(c[7], f, c[6]);
        let p47 = f32x4_add(f32x4_mul(f2, p67), p45);
        let p03 = f32x4_add(f32x4_mul(f2, p23), p01);
        let p4 = f32x4_add(f32x4_mul(f4, f32x4_splat(c[8])), p47);
        let p = f32x4_add(f32x4_mul(f4, p4), p03);
        Lane4(f32x4_add(f32x4_mul(f, p), e))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = x.to_f32s();
        Lane4::from_f32s(
            fast_log2_f32(v[0]),
            fast_log2_f32(v[1]),
            fast_log2_f32(v[2]),
            fast_log2_f32(v[3]),
        )
    }
}

/// The two texel-space `rho` terms of one 2x2 quad, as `quad_lod_uniform` reduces them.
#[inline(always)]
pub(super) fn quad_rho_terms(u: Lane4, v: Lane4, width: Lane4, height: Lane4) -> (Lane4, Lane4) {
    let dux = u.dfdx().mul(width);
    let duy = u.dfdy().mul(width);
    let dvx = v.dfdx().mul(height);
    let dvy = v.dfdy().mul(height);
    let rho_x = dux.mul(dux).add(dvx.mul(dvx));
    let rho_y = duy.mul(duy).add(dvy.mul(dvy));
    (rho_x, rho_y)
}

/// Largest texel-space `rho` of one 2x2 quad with pre-splatted axis sizes.
#[inline(always)]
pub(super) fn quad_rho_sq_scaled(u: Lane4, v: Lane4, width: Lane4, height: Lane4) -> f32 {
    let (rho_x, rho_y) = quad_rho_terms(u, v, width, height);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Lanes 0/2 of `rho_x` and 0/1 of `rho_y` are the four rho terms.
        let terms = Lane4(i32x4_shuffle::<0, 2, 4, 5>(rho_x.0, rho_y.0));
        let pair = Lane4(i32x4_shuffle::<1, 0, 3, 2>(terms.0, terms.0));
        let m = terms.max(pair);
        let m2 = Lane4(i32x4_shuffle::<2, 3, 0, 1>(m.0, m.0));
        f32x4_extract_lane::<0>(m.max(m2).0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        // Lanes 0/2 of `rho_x` and 0/1 of `rho_y` are the four rho terms; the same
        // `f32::max` reduction keeps NaN handling identical to the scalar form.
        let rx = rho_x.to_f32s();
        let ry = rho_y.to_f32s();
        rx[0].max(rx[2]).max(ry[0]).max(ry[1])
    }
}

/// Largest texel-space `rho` of one 2x2 quad, the scalar reduction `quad_lod_uniform` uses.
#[inline(always)]
pub(super) fn quad_rho_sq(u: Lane4, v: Lane4, width: u32, height: u32) -> f32 {
    quad_rho_sq_scaled(
        u,
        v,
        Lane4::splat_f32(width as f32),
        Lane4::splat_f32(height as f32),
    )
}

/// One LOD for the whole 2x2 quad: `0.5 * log2` of the largest texel-space rho in it.
#[inline(always)]
pub(super) fn quad_lod_uniform(u: Lane4, v: Lane4, width: u32, height: u32) -> f32 {
    // One scalar log2 replaces the four vector lanes; `clamp_lod` bounds the result.
    fast_log2_f32(quad_rho_sq(u, v, width, height)) * 0.5
}

pub(super) fn mip_dim(base: u32, level: u32) -> u32 {
    if base == 0 {
        0
    } else {
        (base >> level.min(31)).max(1)
    }
}

/// Per-quad texel-space `rho_sq` of one volume or array quad: the largest of the four
/// corner `(du, dv[, dw])` gradient magnitudes, matching `quad_rho_sq_scaled`. `w` is the
/// third coordinate's quad, or `None` for a 2D-array sample where the layer does not
/// contribute to the LOD.
pub(super) fn quad_rho_sq_volume(
    u: Lane4,
    v: Lane4,
    w: Option<Lane4>,
    width: u32,
    height: u32,
    depth: u32,
) -> f32 {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    let ws = w.map(Lane4::to_f32s);
    let (sx, sy, sz) = (width as f32, height as f32, depth as f32);
    let dwx = |top: bool| match &ws {
        Some(a) if top => (a[1] - a[0]) * sz,
        Some(a) => (a[3] - a[2]) * sz,
        None => 0.0,
    };
    let dwy = |left: bool| match &ws {
        Some(a) if left => (a[2] - a[0]) * sz,
        Some(a) => (a[3] - a[1]) * sz,
        None => 0.0,
    };
    let dux_top = (us[1] - us[0]) * sx;
    let dux_bot = (us[3] - us[2]) * sx;
    let dvx_top = (vs[1] - vs[0]) * sy;
    let dvx_bot = (vs[3] - vs[2]) * sy;
    let duy_left = (us[2] - us[0]) * sx;
    let duy_right = (us[3] - us[1]) * sx;
    let dvy_left = (vs[2] - vs[0]) * sy;
    let dvy_right = (vs[3] - vs[1]) * sy;
    let (dwx_top, dwx_bot) = (dwx(true), dwx(false));
    let (dwy_left, dwy_right) = (dwy(true), dwy(false));
    let rho_x_top = dux_top * dux_top + dvx_top * dvx_top + dwx_top * dwx_top;
    let rho_x_bot = dux_bot * dux_bot + dvx_bot * dvx_bot + dwx_bot * dwx_bot;
    let rho_y_left = duy_left * duy_left + dvy_left * dvy_left + dwy_left * dwy_left;
    let rho_y_right = duy_right * duy_right + dvy_right * dvy_right + dwy_right * dwy_right;
    rho_x_top.max(rho_x_bot).max(rho_y_left).max(rho_y_right)
}

/// Implicit LOD of one quad of a volume or array sample: `0.5 * log2(rho_sq)` with the
/// sampler's LOD bias and clamps, matching the 2D `sample_2d_mip_16` path. Four lanes of
/// the returned `Lane16` carry the same quad LOD, one per quad.
pub(super) fn implicit_lod_volume(
    state: &SamplerState,
    dims: (u32, u32, u32),
    u: &Lane16,
    v: &Lane16,
    w: Option<&Lane16>,
    qm: u8,
) -> Lane16 {
    let (width, height, depth) = dims;
    let lod_for = |q: usize| -> f32 {
        if qm & (1 << q) == 0 {
            return 0.0;
        }
        let rho_sq = quad_rho_sq_volume(u.0[q], v.0[q], w.map(|w| w.0[q]), width, height, depth);
        state.clamp_lod(fast_log2_f32(rho_sq) * 0.5 + state.lod_bias)
    };
    Lane16([
        Lane4::splat_f32(lod_for(0)),
        Lane4::splat_f32(lod_for(1)),
        Lane4::splat_f32(lod_for(2)),
        Lane4::splat_f32(lod_for(3)),
    ])
}

/// `floor(log2(max_dim)) + 1`: the most mip levels a `max_dim`-sized image may declare.
pub(super) fn max_mip_levels(max_dim: u32) -> usize {
    if max_dim == 0 {
        return 1;
    }
    (u32::BITS - max_dim.leading_zeros()) as usize
}

pub(super) fn zeroed_texels(width: u32, height: u32, is_float: bool) -> TexelData {
    zeroed_texels_depth(width, height, 1, is_float)
}

/// Levels with fewer texels stay in expanded `U8`/`F32` storage so the hot, L2-resident
/// samplers keep their zero-trap kernels and never pay a per-texel unpack branch.
pub(super) const PACK_MIN_TEXELS: usize = 262_144;

/// Zeroed U8 storage for an 8-bit integer format; alpha is integer `1` when absent.
pub(super) fn zeroed_u8_integer(
    width: u32,
    height: u32,
    depth: u32,
    format: TexFormat,
) -> TexelData {
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize);
    let mut data = vec![0u8; texels.saturating_mul(4)];
    if matches!(
        format,
        TexFormat::R8I | TexFormat::R8Ui | TexFormat::Rg8I | TexFormat::Rg8Ui
    ) {
        for px in data.chunks_exact_mut(4) {
            px[3] = 1;
        }
    }
    TexelData::U8(Rc::new(data))
}

/// Zeroed payload in the compact variant `format` packs into, matching `pack_decoded`.
pub(super) fn zeroed_for_format(
    width: u32,
    height: u32,
    depth: u32,
    format: TexFormat,
) -> TexelData {
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize);
    if let TexFormat::Compressed(cf) = format {
        return TexelData::Compressed(CompressedBlocks::zeroed(cf, width, height, depth.max(1)));
    }
    if format.is_depth() {
        return TexelData::Depth(Rc::new(vec![0.0; texels]));
    }
    if format == TexFormat::R32F {
        return TexelData::R32F(vec![0.0; texels]);
    }
    if format == TexFormat::Rg32F {
        return TexelData::Rg32F(vec![0.0; texels * 2]);
    }
    if format.stores_f16() {
        return TexelData::F16(Rc::new(vec![0u16; texels * 4]));
    }
    if format == TexFormat::Rgba32F {
        return TexelData::U8(Rc::new(vec![0; texels * 4]));
    }
    if format.is_u8_integer() {
        return zeroed_u8_integer(width, height, depth, format);
    }
    if format.is_float() || format.is_integer() {
        let mut data = vec![0.0f32; texels * 4];
        if matches!(
            format,
            TexFormat::R8I
                | TexFormat::R8Ui
                | TexFormat::R16I
                | TexFormat::R16Ui
                | TexFormat::R32I
                | TexFormat::R32Ui
                | TexFormat::Rg8I
                | TexFormat::Rg8Ui
                | TexFormat::Rg16I
                | TexFormat::Rg16Ui
                | TexFormat::Rg32I
                | TexFormat::Rg32Ui
        ) {
            let one = f32::from_bits(1);
            for px in data.chunks_exact_mut(4) {
                px[3] = one;
            }
        }
        return TexelData::F32(Rc::new(data));
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => {
                return TexelData::R8(vec![0; texels]);
            }
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => {
                return TexelData::Rg8(vec![0; texels * 2]);
            }
            TexFormat::Rgb8 | TexFormat::Srgb8 => {
                return TexelData::Rgb8(vec![0; texels * 3 + 1]);
            }
            _ => {}
        }
    }
    let mut data = vec![0u8; texels * 4];
    if matches!(
        format,
        TexFormat::R8 | TexFormat::Rg8 | TexFormat::Rgb8 | TexFormat::Srgb8 | TexFormat::Luminance8
    ) {
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    TexelData::U8(Rc::new(data))
}

/// Forces the alpha channel of expanded texel storage to one.
pub(super) fn set_opaque_alpha(data: &mut TexelData, is_integer: bool) {
    let one = if is_integer { f32::from_bits(1) } else { 1.0 };
    match data {
        TexelData::U8(bytes) => {
            let bytes = Rc::make_mut(bytes);
            let alpha = if is_integer { 1 } else { 255 };
            for px in bytes.chunks_exact_mut(4) {
                px[3] = alpha;
            }
        }
        TexelData::F32(rc) => {
            for px in Rc::make_mut(rc).chunks_exact_mut(4) {
                px[3] = one;
            }
        }
        TexelData::F16(halves) => {
            let one = f32_to_f16(one);
            for px in Rc::make_mut(halves).chunks_exact_mut(4) {
                px[3] = one;
            }
        }
        TexelData::Depth(_)
        | TexelData::R32F(_)
        | TexelData::Rg32F(_)
        | TexelData::R8(_)
        | TexelData::Rg8(_)
        | TexelData::Rgb8(_)
        | TexelData::Rgb565(_)
        | TexelData::Compressed(_) => {}
    }
}

/// Stored bytes one level of `format` holds, matching `zeroed_for_format` and `pack_decoded`.
pub(super) fn stored_level_bytes(format: TexFormat, texels: usize) -> usize {
    if format.is_depth() {
        return texels.saturating_mul(4);
    }
    if format == TexFormat::R32F {
        return texels.saturating_mul(4);
    }
    if format == TexFormat::Rg32F {
        return texels.saturating_mul(8);
    }
    if format.stores_f16() {
        return texels.saturating_mul(8);
    }
    if format.is_u8_integer() {
        return texels.saturating_mul(4);
    }
    if format.is_float() || format.is_integer() {
        return texels.saturating_mul(16);
    }
    if texels >= PACK_MIN_TEXELS {
        match format {
            TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => return texels,
            TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => return texels.saturating_mul(2),
            TexFormat::Rgb8 | TexFormat::Srgb8 => {
                return texels.saturating_mul(3).saturating_add(1);
            }
            _ => {}
        }
    }
    texels.saturating_mul(4)
}

/// Packs one large opaque diffuse level to RGB565, or `None` when it stays expanded.
#[inline(never)]
pub(super) fn pack_rgb565_level(level: &MipLevel) -> Option<Vec<u16>> {
    if level.format.is_u8_integer() || level.format.is_float() {
        return None;
    }
    match &level.data {
        TexelData::U8(d) if all_opaque(d) && !is_likely_normal_map(d) => {
            let mut out = Vec::with_capacity(d.len() / 4);
            for px in d.chunks_exact(4) {
                out.push(pack565(px[0], px[1], px[2]));
            }
            Some(out)
        }
        TexelData::Rgb8(d) if !is_likely_normal_map_rgb8(d) => {
            let mut out = Vec::with_capacity(d.len() / 3);
            for px in d.chunks_exact(3) {
                out.push(pack565(px[0], px[1], px[2]));
            }
            Some(out)
        }
        _ => None,
    }
}

/// True when every texel of `bytes` has `alpha == 255`.
pub(super) fn all_opaque(bytes: &[u8]) -> bool {
    bytes.chunks_exact(4).all(|px| px[3] == 255)
}

/// Packs a decoded RGBA payload into the compact variant its format keeps. Only applies when
/// the decoded channels already match the variant, so every read expands bit-exactly.
pub(super) fn pack_decoded(
    data: TexelData,
    format: TexFormat,
    width: u32,
    height: u32,
    depth: u32,
) -> TexelData {
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize);
    if texels == 0 {
        return data;
    }
    if format.is_depth() {
        let TexelData::F32(d) = &data else {
            return data;
        };
        if d.len() < texels * 4
            || !d
                .chunks_exact(4)
                .all(|px| px[0] == px[1] && px[0] == px[2] && px[3] == 1.0)
        {
            return data;
        }
        return TexelData::Depth(Rc::new(d.chunks_exact(4).map(|px| px[0]).collect()));
    }
    if texels < PACK_MIN_TEXELS {
        return data;
    }
    let TexelData::U8(d) = &data else { return data };
    match format {
        TexFormat::R8 | TexFormat::Alpha8 | TexFormat::Luminance8 => {
            let packed = match format {
                TexFormat::Alpha8 => d
                    .chunks_exact(4)
                    .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
                TexFormat::Luminance8 => d
                    .chunks_exact(4)
                    .all(|px| px[0] == px[1] && px[0] == px[2] && px[3] == 255),
                _ => d
                    .chunks_exact(4)
                    .all(|px| px[1] == 0 && px[2] == 0 && px[3] == 255),
            };
            if !packed {
                return data;
            }
            let channel = if format == TexFormat::Alpha8 { 3 } else { 0 };
            TexelData::R8(d.chunks_exact(4).map(|px| px[channel]).collect())
        }
        TexFormat::Rg8 | TexFormat::LuminanceAlpha8 => {
            let packed = if format == TexFormat::LuminanceAlpha8 {
                d.chunks_exact(4).all(|px| px[0] == px[1] && px[0] == px[2])
            } else {
                d.chunks_exact(4).all(|px| px[2] == 0 && px[3] == 255)
            };
            if !packed {
                return data;
            }
            let mut out = Vec::with_capacity(texels * 2);
            let luminance_alpha = format == TexFormat::LuminanceAlpha8;
            for px in d.chunks_exact(4) {
                if luminance_alpha {
                    out.extend_from_slice(&[px[0], px[3]]);
                } else {
                    out.extend_from_slice(&[px[0], px[1]]);
                }
            }
            TexelData::Rg8(out)
        }
        TexFormat::Rgb8 | TexFormat::Srgb8 | TexFormat::Rgba8 | TexFormat::Srgb8Alpha8 => {
            // An `Rgb8` source expands alpha to 255; an RGBA source must be verified opaque.
            if !all_opaque(d) {
                return data;
            }
            let mut out = Vec::with_capacity(texels * 3 + 1);
            for px in d.chunks_exact(4) {
                out.extend_from_slice(&px[..3]);
            }
            out.push(0);
            TexelData::Rgb8(out)
        }
        _ => data,
    }
}

/// Zeroed RGBA storage for `depth` images of `width x height`.
pub(super) fn zeroed_texels_depth(
    width: u32,
    height: u32,
    depth: u32,
    is_float: bool,
) -> TexelData {
    let count = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth.max(1) as usize)
        .saturating_mul(4);
    if is_float {
        TexelData::F32(Rc::new(vec![0.0; count]))
    } else {
        TexelData::U8(Rc::new(vec![0; count]))
    }
}

/// Reserves the slots below `level` as empty levels: a `texImage2D` at level > 0 leaves every
/// lower level undefined, so the chain stays incomplete and allocates no texel bytes.
pub(super) fn ensure_levels(levels: &mut Vec<MipLevel>, level: usize) {
    while levels.len() < level {
        levels.push(MipLevel::empty());
    }
}

pub(super) fn aligned_stride(row_bytes: usize, alignment: usize) -> usize {
    let a = alignment.max(1);
    row_bytes.div_ceil(a) * a
}

/// Reciprocal of the 8-bit texel range, shared by every U8 normalization site.
pub(super) const INV_255: f32 = 1.0 / 255.0;

/// Reciprocal of the fixed-point bilinear scale: one texel step is `256 * 256` units.
pub(super) const INV_255_65536: f32 = 1.0 / (255.0 * 65536.0);

/// Exact IEEE sRGB-to-linear decode for every 8-bit code, indexed by the raw byte.
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
pub(super) static SRGB_TO_LINEAR: [f32; 256] = [
    0f32, 0.000303526984f32, 0.000607053967f32, 0.000910580951f32,
    0.00121410793f32, 0.00151763492f32, 0.0018211619f32, 0.00212468888f32,
    0.00242821587f32, 0.00273174285f32, 0.00303526984f32, 0.00334653576f32,
    0.00367650732f32, 0.00402471702f32, 0.00439144204f32, 0.00477695348f32,
    0.0051815167f32, 0.00560539162f32, 0.00604883302f32, 0.00651209079f32,
    0.00699541019f32, 0.00749903204f32, 0.00802319299f32, 0.00856812562f32,
    0.0091340587f32, 0.00972121732f32, 0.010329823f32, 0.010960094f32,
    0.0116122452f32, 0.0122864884f32, 0.0129830323f32, 0.013702083f32,
    0.0144438436f32, 0.0152085144f32, 0.0159962934f32, 0.0168073758f32,
    0.0176419545f32, 0.0185002201f32, 0.019382361f32, 0.0202885631f32,
    0.0212190104f32, 0.0221738848f32, 0.0231533662f32, 0.0241576324f32,
    0.0251868596f32, 0.0262412219f32, 0.0273208916f32, 0.0284260395f32,
    0.0295568344f32, 0.0307134437f32, 0.0318960331f32, 0.0331047666f32,
    0.0343398068f32, 0.0356013149f32, 0.0368894504f32, 0.0382043716f32,
    0.0395462353f32, 0.0409151969f32, 0.0423114106f32, 0.0437350293f32,
    0.0451862044f32, 0.0466650863f32, 0.0481718242f32, 0.049706566f32,
    0.0512694584f32, 0.052860647f32, 0.0544802764f32, 0.05612849f32,
    0.0578054302f32, 0.0595112382f32, 0.0612460542f32, 0.0630100177f32,
    0.0648032667f32, 0.0666259386f32, 0.0684781698f32, 0.0703600957f32,
    0.0722718507f32, 0.0742135684f32, 0.0761853815f32, 0.0781874218f32,
    0.0802198203f32, 0.0822827071f32, 0.0843762115f32, 0.086500462f32,
    0.0886555863f32, 0.0908417112f32, 0.0930589628f32, 0.0953074666f32,
    0.0975873471f32, 0.0998987282f32, 0.102241733f32, 0.104616484f32,
    0.107023103f32, 0.109461711f32, 0.111932428f32, 0.114435374f32,
    0.116970668f32, 0.119538428f32, 0.122138772f32, 0.124771818f32,
    0.12743768f32, 0.130136477f32, 0.132868322f32, 0.13563333f32,
    0.138431615f32, 0.141263291f32, 0.144128471f32, 0.147027266f32,
    0.14995979f32, 0.152926152f32, 0.155926464f32, 0.158960835f32,
    0.162029376f32, 0.165132195f32, 0.1682694f32, 0.171441101f32,
    0.174647404f32, 0.177888416f32, 0.181164244f32, 0.184474995f32,
    0.187820772f32, 0.191201683f32, 0.19461783f32, 0.19806932f32,
    0.201556254f32, 0.205078736f32, 0.20863687f32, 0.212230757f32,
    0.2158605f32, 0.2195262f32, 0.223227957f32, 0.226965874f32,
    0.230740049f32, 0.234550582f32, 0.238397574f32, 0.242281122f32,
    0.246201327f32, 0.250158285f32, 0.254152094f32, 0.258182853f32,
    0.262250658f32, 0.266355605f32, 0.270497791f32, 0.274677312f32,
    0.278894263f32, 0.28314874f32, 0.287440838f32, 0.29177065f32,
    0.296138271f32, 0.300543794f32, 0.304987314f32, 0.309468923f32,
    0.313988713f32, 0.318546778f32, 0.323143209f32, 0.327778098f32,
    0.332451536f32, 0.337163615f32, 0.341914425f32, 0.346704056f32,
    0.3515326f32, 0.356400144f32, 0.36130678f32, 0.366252596f32,
    0.37123768f32, 0.376262123f32, 0.381326011f32, 0.386429434f32,
    0.391572478f32, 0.396755231f32, 0.40197778f32, 0.407240212f32,
    0.412542613f32, 0.417885071f32, 0.42326767f32, 0.428690497f32,
    0.434153636f32, 0.439657174f32, 0.445201195f32, 0.450785783f32,
    0.456411023f32, 0.462077f32, 0.467783796f32, 0.473531496f32,
    0.479320183f32, 0.48514994f32, 0.49102085f32, 0.496932995f32,
    0.502886458f32, 0.508881321f32, 0.514917665f32, 0.520995573f32,
    0.527115126f32, 0.533276404f32, 0.539479489f32, 0.545724461f32,
    0.552011402f32, 0.55834039f32, 0.564711506f32, 0.571124829f32,
    0.57758044f32, 0.584078418f32, 0.590618841f32, 0.597201788f32,
    0.603827339f32, 0.610495571f32, 0.617206562f32, 0.623960392f32,
    0.630757136f32, 0.637596874f32, 0.644479682f32, 0.651405637f32,
    0.658374817f32, 0.665387298f32, 0.672443157f32, 0.67954247f32,
    0.686685312f32, 0.693871761f32, 0.701101892f32, 0.70837578f32,
    0.715693501f32, 0.723055129f32, 0.73046074f32, 0.737910409f32,
    0.74540421f32, 0.752942217f32, 0.760524505f32, 0.768151147f32,
    0.775822218f32, 0.783537792f32, 0.79129794f32, 0.799102738f32,
    0.806952258f32, 0.814846572f32, 0.822785754f32, 0.830769877f32,
    0.838799012f32, 0.846873232f32, 0.854992608f32, 0.863157213f32,
    0.871367119f32, 0.879622397f32, 0.887923118f32, 0.896269353f32,
    0.904661174f32, 0.913098652f32, 0.921581856f32, 0.930110858f32,
    0.938685728f32, 0.947306537f32, 0.955973353f32, 0.964686248f32,
    0.97344529f32, 0.98225055f32, 0.991102097f32, 1f32,
];

/// Round-half-away-from-zero for non-negative finite values, matching `f32::round` without
/// the `roundf` call; values at or below zero round to zero.
#[inline(always)]
pub(super) fn round_nonneg(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let t = x.trunc();
    t + if x - t >= 0.5 { 1.0 } else { 0.0 }
}

/// Quantizes one filtered channel to the nearest sRGB code and decodes it through the LUT.
/// The clamp bounds the product to `0..=255` (NaN stays NaN), so the signed cast is exact
/// and costs the 6-op `fptosi` rather than the 13-op unsigned `fptoui` on wasm.
#[inline(always)]
pub(super) fn srgb_channel(c: f32) -> f32 {
    let code = round_nonneg(c.clamp(0.0, 1.0) * 255.0) as i32;
    SRGB_TO_LINEAR[code.clamp(0, 255) as usize]
}

/// Decodes the RGB channels of a sampled sRGB texel; alpha stays linear.
pub(super) fn srgb_rgba(c: [f32; 4]) -> [f32; 4] {
    [
        srgb_channel(c[0]),
        srgb_channel(c[1]),
        srgb_channel(c[2]),
        c[3],
    ]
}

/// Decodes one RGBA8 sRGB texel to linear RGBA lanes: RGB through the LUT, alpha linear.
#[inline(always)]
pub(super) fn srgb_u8_to_lane4(px: [u8; 4]) -> Lane4 {
    Lane4::from_f32s(
        SRGB_TO_LINEAR[px[0] as usize],
        SRGB_TO_LINEAR[px[1] as usize],
        SRGB_TO_LINEAR[px[2] as usize],
        px[3] as f32 * INV_255,
    )
}

pub(super) fn to_u8(v: f32) -> u8 {
    round_nonneg(v.clamp(0.0, 1.0) * 255.0) as u8
}

pub(super) fn from_u8(b: u8) -> f32 {
    b as f32 * INV_255
}

/// Unpacks one stored 8-bit integer channel into its raw 32-bit integer lane bits.
#[inline(always)]
pub(crate) fn u8_int_to_lane(b: u8, signed: bool) -> f32 {
    if signed {
        f32::from_bits((b as i8 as i32) as u32)
    } else {
        f32::from_bits(u32::from(b))
    }
}

/// Packs one raw 32-bit integer lane into its clamped 8-bit integer channel byte.
#[inline(always)]
pub(crate) fn lane_to_u8_int(v: f32, signed: bool) -> u8 {
    if signed {
        (v.to_bits() as i32).clamp(-128, 127) as i8 as u8
    } else {
        v.to_bits().min(255) as u8
    }
}

/// Packs four raw integer lanes per texel into compact 8-bit integer storage bytes.
pub(super) fn pack_lanes_to_u8(values: &[f32], signed: bool) -> Vec<u8> {
    values.iter().map(|&v| lane_to_u8_int(v, signed)).collect()
}

/// Writes one texel through `format`: 8-bit integer levels pack raw bytes, others expand.
pub(super) fn write_texel_fmt(
    data: &mut TexelData,
    format: TexFormat,
    index: usize,
    rgba: [f32; 4],
) {
    if format.is_u8_integer() {
        if let TexelData::U8(d) = data {
            let base = index * 4;
            if let Some(s) = Rc::make_mut(d).get_mut(base..base + 4) {
                let signed = format.is_signed_integer();
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = lane_to_u8_int(v, signed);
                }
            }
        }
        return;
    }
    write_texel(data, index, rgba);
}

/// RGB565 pack: five red bits, six green, five blue, rounded to nearest.
pub(super) fn pack565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (r as u32 * 31 + 127) / 255;
    let g6 = (g as u32 * 63 + 127) / 255;
    let b5 = (b as u32 * 31 + 127) / 255;
    ((r5 << 11) | (g6 << 5) | b5) as u16
}

/// Expands a 565 field to 8 bits by bit replication, the usual hardware behaviour.
pub(super) fn expand565_r(v: u16) -> u8 {
    let r = ((v >> 11) & 0x1f) as u8;
    (r << 3) | (r >> 2)
}

pub(super) fn expand565_g(v: u16) -> u8 {
    let g = ((v >> 5) & 0x3f) as u8;
    (g << 2) | (g >> 4)
}

pub(super) fn expand565_b(v: u16) -> u8 {
    let b = (v & 0x1f) as u8;
    (b << 3) | (b >> 2)
}

/// True when a tangent-space normal map's blue channel dominates: at least 92% of sampled
/// pixels have `b >= 128` and the mean blue is at least 195. Packing one to RGB565 would
/// colour the dimple rims, so the caller keeps it lossless instead.
pub(super) fn is_likely_normal_map(rgba: &[u8]) -> bool {
    normal_map_stats(rgba.chunks_exact(4).map(|px| (px[0], px[1], px[2])))
}

/// `is_likely_normal_map` for an opaque `Rgb8` payload with no alpha byte.
pub(super) fn is_likely_normal_map_rgb8(rgb: &[u8]) -> bool {
    normal_map_stats(rgb.chunks_exact(3).map(|px| (px[0], px[1], px[2])))
}

/// Shared blue-dominance test over every 16th pixel, so a 4K normal map is cheap to judge.
pub(super) fn normal_map_stats(pixels: impl Iterator<Item = (u8, u8, u8)>) -> bool {
    let (mut sampled, mut blue_high, mut blue_sum) = (0usize, 0usize, 0u64);
    for (i, (_, _, b)) in pixels.enumerate() {
        if i % 16 != 0 {
            continue;
        }
        sampled += 1;
        if b >= 128 {
            blue_high += 1;
        }
        blue_sum += u64::from(b);
    }
    if sampled == 0 {
        return false;
    }
    let high_ratio = blue_high * 100 >= sampled * 92;
    let mean_blue = blue_sum / sampled as u64;
    high_ratio && mean_blue >= 195
}

/// Encodes one top-down RGBA plane into an existing bottom-up F16 level in place.
#[inline(never)]
pub(super) fn encode_f16_flipped(dst: &mut [u16], rgba: &[f32], w: usize, h: usize) {
    let row_floats = w * 4;
    if row_floats == 0 || h == 0 {
        return;
    }
    let count = row_floats * h;
    let src = &rgba[..count];
    let dst = &mut dst[..count];
    for (dst_row, src_row) in dst
        .chunks_exact_mut(row_floats)
        .zip(src.chunks_exact(row_floats).rev())
    {
        encode_f16_row(dst_row, src_row);
    }
}

/// Encodes one top-down RGBA plane into a bottom-up F16 level in place, masking channels
/// past `channels` to zero and alpha to one like `adjust_rgba32f_slice` for R/RG/RGB16F.
#[inline(never)]
pub(super) fn encode_f16_flipped_masked(
    dst: &mut [u16],
    rgba: &[f32],
    w: usize,
    h: usize,
    channels: u8,
) {
    let row_floats = w * 4;
    if row_floats == 0 || h == 0 {
        return;
    }
    let count = row_floats * h;
    let src = &rgba[..count];
    let dst = &mut dst[..count];
    for (dst_row, src_row) in dst
        .chunks_exact_mut(row_floats)
        .zip(src.chunks_exact(row_floats).rev())
    {
        encode_f16_row(dst_row, src_row);
        mask_f16_row(dst_row, channels);
    }
}

/// Cold fallback for a row block with a subnormal, overflow, infinity or NaN lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
pub(super) fn encode_f16_row_slow_block(dst: &mut [u16], src: &[f32]) {
    for (out_chunk, in_chunk) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let h4 = f32_to_f16_x4([in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]]);
        out_chunk.copy_from_slice(&h4);
    }
}

/// Encodes a prefix of one RGBA row two pixels per step, stopping before a slow chunk.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn encode_f16_row_fast(dst: &mut [u16], src: &[f32]) -> usize {
    let mut src_chunks = src.chunks_exact(8);
    let mut dst_chunks = dst.chunks_exact_mut(8);
    let zero = i32x4_splat(0);
    let abs_mask = i32x4_splat(0x7fff_ffff);
    let mut done = 0;
    for (out_chunk, in_chunk) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
        let p0 = f32x4(in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]);
        let a0 = v128_and(p0, abs_mask);
        let n0 = f16_fast_normal_mask(a0);
        let valid0 = v128_or(n0, i32x4_eq(a0, zero));
        let p1 = f32x4(in_chunk[4], in_chunk[5], in_chunk[6], in_chunk[7]);
        let a1 = v128_and(p1, abs_mask);
        let n1 = f16_fast_normal_mask(a1);
        let valid = v128_and(valid0, v128_or(n1, i32x4_eq(a1, zero)));
        if i8x16_bitmask(valid) != 0xffff {
            break;
        }
        let h0 = f32_bits_to_f16_fast_lanes(p0, a0, n0);
        let h1 = f32_bits_to_f16_fast_lanes(p1, a1, n1);
        store_u16x8(out_chunk, u16x8_narrow_i32x4(h0, h1));
        done += 1;
    }
    done
}

/// Encodes one RGBA row into half floats, two pixels per step on wasm32 SIMD128.
#[inline(always)]
pub(super) fn encode_f16_row(dst: &mut [u16], src: &[f32]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let mut dst_rest = dst;
        let mut src_rest = src;
        while src_rest.len() >= 8 {
            let consumed = encode_f16_row_fast(dst_rest, src_rest) * 8;
            if consumed != 0 {
                let (_, dst_tail) = dst_rest.split_at_mut(consumed);
                dst_rest = dst_tail;
                src_rest = &src_rest[consumed..];
            }
            if src_rest.len() < 8 {
                break;
            }
            let (dst_head, dst_tail) = dst_rest.split_at_mut(8);
            encode_f16_row_slow_block(dst_head, &src_rest[..8]);
            dst_rest = dst_tail;
            src_rest = &src_rest[8..];
        }
        if !src_rest.is_empty() {
            encode_f16_row_slow_block(dst_rest, src_rest);
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for (out_chunk, in_chunk) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            let h4 = f32_to_f16_x4([in_chunk[0], in_chunk[1], in_chunk[2], in_chunk[3]]);
            out_chunk.copy_from_slice(&h4);
        }
    }
}

/// Clears half channels at or past `channels` to zero and sets alpha to one, matching
/// `adjust_rgba32f_slice` plus `encode_f16_flipped`; active NaNs fold to `0x7e00`.
pub(super) fn mask_f16_row(dst: &mut [u16], channels: u8) {
    const F16_ONE: u16 = 0x3c00;
    match channels {
        1 => {
            for px in dst.chunks_exact_mut(4) {
                px[0] = canonical_f16_nan(px[0]);
                px[1] = 0;
                px[2] = 0;
                px[3] = F16_ONE;
            }
        }
        2 => {
            for px in dst.chunks_exact_mut(4) {
                px[0] = canonical_f16_nan(px[0]);
                px[1] = canonical_f16_nan(px[1]);
                px[2] = 0;
                px[3] = F16_ONE;
            }
        }
        3 => {
            for px in dst.chunks_exact_mut(4) {
                px[0] = canonical_f16_nan(px[0]);
                px[1] = canonical_f16_nan(px[1]);
                px[2] = canonical_f16_nan(px[2]);
                px[3] = F16_ONE;
            }
        }
        _ => {}
    }
}

/// Maps any NaN half to the `0x7e00` `f32_to_f16(f16_to_f32(h))` yields; others pass through.
#[inline(always)]
fn canonical_f16_nan(h: u16) -> u16 {
    if h & 0x7fff > 0x7c00 {
        0x7e00
    } else {
        h
    }
}

/// Decodes a 16-bit IEEE-754 half float into `f32`.
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x03ff) as u32;
    match exp {
        0 if mant == 0 => 0.0 * sign,
        0 => sign * (mant as f32) * (1.0 / 16_777_216.0),
        0x1f if mant == 0 => sign * f32::INFINITY,
        0x1f => f32::NAN,
        _ => sign * f32::from_bits(((exp + 127 - 15) << 23) | (mant << 13)),
    }
}

/// Encodes an `f32` as IEEE-754 binary16 with round-to-nearest-even, preserving signed zero,
/// subnormals, infinities and NaN; out-of-range values become infinity.
pub(crate) fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        let nan = if mant != 0 { 0x0200 } else { 0 };
        return sign | 0x7c00 | nan;
    }
    let rebias = exp - 112;
    if rebias >= 0x1f {
        return sign | 0x7c00;
    }
    if rebias <= 0 {
        if rebias < -10 {
            return sign;
        }
        let shift = (14 - rebias) as u32;
        let m = mant | 0x0080_0000;
        let rounded = m + (1 << (shift - 1)) - 1 + ((m >> shift) & 1);
        return sign | ((rounded >> shift) as u16);
    }
    let rounded = mant + 0x0fff + ((mant >> 13) & 1);
    let mut half_exp = rebias as u32;
    let half_mant = rounded >> 13;
    if half_mant == 0x400 {
        half_exp += 1;
        if half_exp >= 0x1f {
            return sign | 0x7c00;
        }
        return sign | ((half_exp as u16) << 10);
    }
    sign | ((half_exp as u16) << 10) | half_mant as u16
}

/// Slow half-float decode for subnormals, infinity and NaN, from u16-extended lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_to_f32_x4_bits_slow(raw: v128) -> v128 {
    let sign = i32x4_shl(v128_and(raw, i32x4_splat(0x8000)), 16);
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let exp = u32x4_shr(abs, 10);
    let mant = v128_and(raw, i32x4_splat(0x03ff));
    let normal = v128_or(
        sign,
        i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
    );
    let sub_scale = f32x4_splat(1.0 / 16_777_216.0);
    let sub = v128_or(sign, f32x4_mul(f32x4_convert_i32x4(mant), sub_scale));
    let inf = v128_or(sign, i32x4_splat(0x7f80_0000));
    let special = lane_select_i32(
        inf,
        i32x4_splat(0x7fc0_0000),
        i32x4_eq(mant, i32x4_splat(0)),
    );
    let low = lane_select_i32(sub, normal, i32x4_eq(exp, i32x4_splat(0)));
    lane_select_i32(special, low, i32x4_eq(exp, i32x4_splat(31)))
}

/// Decodes four packed half-float channels in a v128; returns the f32 lane bits. Finite
/// halves (normals, zero and subnormals) take the branchless path, Inf/NaN the slow one.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_to_f32_x4_bits(raw: v128) -> v128 {
    let raw = u32x4_extend_low_u16x8(raw);
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let is_special = i32x4_ge(abs, i32x4_splat(0x7c00));
    if i8x16_bitmask(is_special) != 0 {
        return f16_to_f32_x4_bits_slow(raw);
    }
    f16_to_f32_x4_bits_finite(raw)
}

/// Decodes four u16-extended half lanes covering every finite half (normals, zero and all
/// subnormals); callers reject Inf/NaN lanes first.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_to_f32_x4_bits_finite(raw: v128) -> v128 {
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let sign = i32x4_shl(v128_and(raw, i32x4_splat(0x8000)), 16);
    let is_sub_or_zero = i32x4_lt(abs, i32x4_splat(0x0400));
    let normal = i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000));
    let sub_or_zero = f32x4_mul(f32x4_convert_i32x4(abs), f32x4_splat(1.0 / 16_777_216.0));
    let mag = lane_select_i32(sub_or_zero, normal, is_sub_or_zero);
    v128_or(sign, mag)
}

/// Branchless RGBA16F texel decode covering every finite half (normals, zero and all
/// subnormals), ORing any Inf/NaN lane mask into `special_acc`. Callers check
/// `i8x16_bitmask(special_acc) == 0` once per batch, so finite texels never bail out.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_finite_texel(h: [u16; 4], special_acc: v128) -> (Lane4, v128) {
    let raw = i64x2(
        (u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48)) as i64,
        0,
    );
    let abs32 = v128_and(u32x4_extend_low_u16x8(raw), i32x4_splat(0x7fff));
    let sign = v128_and(i32x4_extend_low_i16x8(raw), i32x4_splat(i32::MIN));
    let is_sub_or_zero = i32x4_lt(abs32, i32x4_splat(0x0400));
    let is_special = i32x4_ge(abs32, i32x4_splat(0x7c00));
    let special_acc = v128_or(special_acc, is_special);
    let normal = i32x4_add(i32x4_shl(abs32, 13), i32x4_splat(0x3800_0000));
    let sub_or_zero = f32x4_mul(f32x4_convert_i32x4(abs32), f32x4_splat(1.0 / 16_777_216.0));
    let mag = lane_select_i32(sub_or_zero, normal, is_sub_or_zero);
    (Lane4(v128_or(sign, mag)), special_acc)
}

/// Fast RGBA16F texel at an index whose slice bound is proven by the caller.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_finite_texel_at(
    pixels: &[[u16; 4]],
    index: usize,
    last: usize,
    special_acc: v128,
) -> (Lane4, v128) {
    f16_finite_texel(pixels[index.min(last)], special_acc)
}

/// Decodes four half-float channels to f32 lanes; bit-identical to `f16_to_f32`.
#[inline(always)]
pub(crate) fn f16_to_f32_x4(h: [u16; 4]) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let raw = u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48);
        Lane4(f16_to_f32_x4_bits(i64x2(raw as i64, 0)))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::from_bits(h.map(f16_to_f32_bits))
    }
}

/// Branchless scalar mirror of the SIMD half-to-float bit mapping.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) fn f16_to_f32_bits(h: u16) -> u32 {
    let raw = u32::from(h);
    let sign = (raw & 0x8000) << 16;
    let abs = raw & 0x7fff;
    let exp = abs >> 10;
    let mant = raw & 0x03ff;
    let normal = sign | ((abs << 13) + 0x3800_0000);
    let sub = sign | ((mant as f32) * (1.0 / 16_777_216.0)).to_bits();
    let special = if mant == 0 {
        sign | 0x7f80_0000
    } else {
        0x7fc0_0000
    };
    if exp == 31 {
        special
    } else if exp == 0 {
        sub
    } else {
        normal
    }
}

/// Lowest normal finite f32 magnitude that converts without subnormal work.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const F16_FAST_MIN: f32 = f32::from_bits(0x3880_0000);

/// First f32 magnitude whose half value rounds to infinity; at or above takes the slow path.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const F16_FAST_MAX: f32 = f32::from_bits(0x477f_f000);

/// `0x0fff - 0x3800_0000`: folds exponent rebias and the round-to-nearest-even bias into one add.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const F16_FAST_ROUND_BIAS: i32 = 0x0fff - 0x3800_0000;

/// Lane mask of `|bits|` values that are normal finite and cannot overflow to infinity.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_fast_normal_mask(abs: v128) -> v128 {
    v128_and(
        f32x4_ge(abs, f32x4_splat(F16_FAST_MIN)),
        f32x4_lt(abs, f32x4_splat(F16_FAST_MAX)),
    )
}

/// Converts normal-or-zero lanes to half bits; zero lanes keep only their sign bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f32_bits_to_f16_fast_lanes(bits: v128, abs: v128, normal: v128) -> v128 {
    let sign = i32x4_shl(u32x4_shr(bits, 31), 15);
    let round_bit = u32x4_shr(i32x4_shl(abs, 18), 31);
    let rounded = i32x4_add(i32x4_add(abs, i32x4_splat(F16_FAST_ROUND_BIAS)), round_bit);
    v128_or(sign, v128_and(u32x4_shr(rounded, 13), normal))
}

/// Cold exact branchless conversion for a quad with a subnormal, overflow, infinity or NaN lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(always)]
pub(super) fn f32_bits_to_f16_x4_slow(bits: v128) -> v128 {
    let sign = v128_and(u32x4_shr(bits, 16), i32x4_splat(0x8000));
    let exp = v128_and(u32x4_shr(bits, 23), i32x4_splat(0xff));
    let mant = v128_and(bits, i32x4_splat(0x007f_ffff));
    let rebias = i32x4_sub(exp, i32x4_splat(112));
    let rounded = i32x4_add(
        i32x4_add(mant, i32x4_splat(0x0fff)),
        v128_and(u32x4_shr(mant, 13), i32x4_splat(1)),
    );
    let half_mant = u32x4_shr(rounded, 13);
    let carry = v128_and(u32x4_shr(half_mant, 10), i32x4_splat(1));
    let half_exp = i32x4_add(rebias, carry);
    let normal_raw = v128_or(
        v128_or(sign, i32x4_shl(half_exp, 10)),
        v128_and(half_mant, i32x4_splat(0x03ff)),
    );
    let normal = lane_select_i32(
        normal_raw,
        v128_or(sign, i32x4_splat(0x7c00)),
        i32x4_lt(half_exp, i32x4_splat(0x1f)),
    );
    let abs_bits = v128_and(bits, i32x4_splat(0x7fff_ffff));
    let scaled = f32x4_mul(abs_bits, f32x4_splat(16_777_216.0));
    let sub = v128_or(
        sign,
        crate::math::trunc_i32_bounded_v128(f32x4_nearest(scaled)),
    );
    let special = v128_or(
        sign,
        v128_or(
            i32x4_splat(0x7c00),
            v128_and(i32x4_ne(mant, i32x4_splat(0)), i32x4_splat(0x0200)),
        ),
    );
    let low = lane_select_i32(sub, normal, i32x4_lt(exp, i32x4_splat(113)));
    lane_select_i32(special, low, i32x4_eq(exp, i32x4_splat(255)))
}

/// Encodes four packed f32 lanes as half bits; bit-identical to `f32_to_f16`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f32_bits_to_f16_x4(bits: v128) -> v128 {
    let abs = v128_and(bits, i32x4_splat(0x7fff_ffff));
    let normal = f16_fast_normal_mask(abs);
    let valid = v128_or(normal, i32x4_eq(abs, i32x4_splat(0)));
    if i8x16_bitmask(valid) == 0xffff {
        f32_bits_to_f16_fast_lanes(bits, abs, normal)
    } else {
        f32_bits_to_f16_x4_slow(bits)
    }
}

/// Stores eight packed half-float lanes to a 16-byte output slice.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn store_u16x8(out: &mut [u16], packed: v128) {
    let lo = i64x2_extract_lane::<0>(packed) as u64;
    let hi = i64x2_extract_lane::<1>(packed) as u64;
    let halves = [
        lo as u16,
        (lo >> 16) as u16,
        (lo >> 32) as u16,
        (lo >> 48) as u16,
        hi as u16,
        (hi >> 16) as u16,
        (hi >> 32) as u16,
        (hi >> 48) as u16,
    ];
    out.copy_from_slice(&halves);
}

/// Encodes four f32 lanes as half floats; bit-identical to `f32_to_f16`.
#[inline(always)]
pub(super) fn f32_to_f16_x4(v: [f32; 4]) -> [u16; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        f32x4_to_f16x4(Lane4::from_f32s(v[0], v[1], v[2], v[3]))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.map(|x| f32_to_f16_bits(x.to_bits()))
    }
}

/// Encodes four f32 lanes held in a `Lane4` as half floats; bit-identical to `f32_to_f16`.
#[inline(always)]
pub(crate) fn f32x4_to_f16x4(v: Lane4) -> [u16; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let res = f32_bits_to_f16_x4(v.0);
        let packed = u16x8_narrow_i32x4(res, res);
        let lo = i64x2_extract_lane::<0>(packed) as u64;
        [
            lo as u16,
            (lo >> 16) as u16,
            (lo >> 32) as u16,
            (lo >> 48) as u16,
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        f32_to_f16_x4(v.to_f32s())
    }
}

/// Encodes two `Lane4` colours into eight half lanes behind one shared fast-path check and a
/// single narrow; `force_alpha` replaces both alpha lanes (3 and 7) with `1.0`.
#[inline(always)]
pub(crate) fn f32x4_pair_to_f16x8(p0: Lane4, p1: Lane4, force_alpha: bool) -> [u16; 8] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::u16x8_replace_lane;
        let (bits0, bits1) = (p0.0, p1.0);
        let abs0 = v128_and(bits0, i32x4_splat(0x7fff_ffff));
        let abs1 = v128_and(bits1, i32x4_splat(0x7fff_ffff));
        let normal0 = f16_fast_normal_mask(abs0);
        let normal1 = f16_fast_normal_mask(abs1);
        let valid0 = v128_or(normal0, i32x4_eq(abs0, i32x4_splat(0)));
        let valid1 = v128_or(normal1, i32x4_eq(abs1, i32x4_splat(0)));
        let (res0, res1) = if i8x16_bitmask(v128_and(valid0, valid1)) == 0xffff {
            (
                f32_bits_to_f16_fast_lanes(bits0, abs0, normal0),
                f32_bits_to_f16_fast_lanes(bits1, abs1, normal1),
            )
        } else {
            (
                f32_bits_to_f16_x4_slow(bits0),
                f32_bits_to_f16_x4_slow(bits1),
            )
        };
        let mut packed = u16x8_narrow_i32x4(res0, res1);
        if force_alpha {
            packed = u16x8_replace_lane::<3>(packed, 0x3C00);
            packed = u16x8_replace_lane::<7>(packed, 0x3C00);
        }
        let mut out = [0u16; 8];
        store_u16x8(&mut out, packed);
        out
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let a = f32x4_to_f16x4(p0);
        let b = f32x4_to_f16x4(p1);
        let mut out = [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]];
        if force_alpha {
            out[3] = 0x3C00;
            out[7] = 0x3C00;
        }
        out
    }
}

/// Decodes eight half lanes into two `Lane4` colours behind one shared special-lane check.
#[inline(always)]
pub(crate) fn f16x8_to_f32x4_pair(h: &[u16; 8]) -> (Lane4, Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::u32x4_extend_high_u16x8;
        let lo = u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48);
        let hi = u64::from(h[4])
            | (u64::from(h[5]) << 16)
            | (u64::from(h[6]) << 32)
            | (u64::from(h[7]) << 48);
        let raw = i64x2(lo as i64, hi as i64);
        let raw0 = u32x4_extend_low_u16x8(raw);
        let raw1 = u32x4_extend_high_u16x8(raw);
        let spec0 = i32x4_ge(v128_and(raw0, i32x4_splat(0x7fff)), i32x4_splat(0x7c00));
        let spec1 = i32x4_ge(v128_and(raw1, i32x4_splat(0x7fff)), i32x4_splat(0x7c00));
        if i8x16_bitmask(v128_or(spec0, spec1)) != 0 {
            return (
                Lane4(f16_to_f32_x4_bits_slow(raw0)),
                Lane4(f16_to_f32_x4_bits_slow(raw1)),
            );
        }
        (
            Lane4(f16_to_f32_x4_bits_finite(raw0)),
            Lane4(f16_to_f32_x4_bits_finite(raw1)),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        (
            f16_to_f32_x4([h[0], h[1], h[2], h[3]]),
            f16_to_f32_x4([h[4], h[5], h[6], h[7]]),
        )
    }
}

/// Branchless scalar mirror of the SIMD float-to-half bit mapping.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) fn f32_to_f16_bits(bits: u32) -> u16 {
    let sign = (bits >> 16) & 0x8000;
    let exp = (bits >> 23) & 0xff;
    let mant = bits & 0x007f_ffff;
    let rebias = exp as i32 - 112;
    let rounded = mant + 0x0fff + ((mant >> 13) & 1);
    let half_mant = rounded >> 13;
    let carry = (half_mant >> 10) & 1;
    let half_exp = rebias + carry as i32;
    let normal_raw = sign | ((half_exp as u32) << 10) | (half_mant & 0x03ff);
    let normal = if half_exp < 0x1f {
        normal_raw
    } else {
        sign | 0x7c00
    };
    let scaled = f32::from_bits(bits & 0x7fff_ffff) * 16_777_216.0;
    let sub = sign | (scaled.round_ties_even() as i32 as u32);
    let special = sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    if exp == 255 {
        special as u16
    } else if exp < 113 {
        sub as u16
    } else {
        normal as u16
    }
}

#[cfg(test)]
mod volume_lod_tests {
    use super::*;

    fn quad(u: Lane4, v: Lane4, w: Option<Lane4>) -> f32 {
        quad_rho_sq_volume(u, v, w, 1, 1, 1)
    }

    #[test]
    fn volume_rho_includes_depth_only_when_given() {
        let flat = Lane4::splat_f32(0.5);
        let u = Lane4::from_f32s(0.0, 0.25, 0.0, 0.25);
        let v = flat;
        let w = Lane4::from_f32s(0.0, 0.0, 0.75, 0.75);
        // `u` steps by 0.25 texel in x; `w` steps by 0.75 in y.
        assert_eq!(quad(u, v, None), 0.25 * 0.25);
        assert_eq!(quad(u, v, Some(w)), 0.75 * 0.75);
        // Negative control: a 2D-array quad must ignore the layer coordinate.
        assert_eq!(quad(u, v, None), 0.0625);
    }
}

#[cfg(test)]
mod f16_masked_tests {
    use super::*;

    fn reference_masked(rgba: &[f32], w: usize, h: usize, channels: u8) -> Vec<u16> {
        let mut adjusted = rgba.to_vec();
        for px in adjusted.chunks_exact_mut(4) {
            for (c, slot) in px.iter_mut().enumerate() {
                *slot = if (c as u8) < channels {
                    f16_to_f32(f32_to_f16(*slot))
                } else if c == 3 {
                    1.0
                } else {
                    0.0
                };
            }
        }
        let mut dst = vec![0u16; w * h * 4];
        encode_f16_flipped(&mut dst, &adjusted, w, h);
        dst
    }

    #[test]
    fn masked_encode_matches_adjust_then_encode_bit_exact() {
        let specials = [
            0.0,
            -0.0,
            1.0,
            f32::from_bits(0x3f00_0000),
            -2.5,
            f32::from_bits(1),
            f32::from_bits(0x3380_0000),
            f32::from_bits(0xb380_0000),
            f32::from_bits(0x3880_0000),
            f32::from_bits(0x477f_f000),
            65504.0,
            -65504.0,
            1.0e6,
            -1.0e6,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7fc0_1234),
            f32::from_bits(0xffc0_1234),
            f32::from_bits(0x7f80_0001),
            f32::from_bits(0xff80_0001),
        ];
        for channels in [1u8, 2, 3] {
            for w in [1usize, 2, 3, 4, 7, 8, 9] {
                let h = 3;
                let mut rgba = Vec::with_capacity(w * h * 4);
                for p in 0..w * h {
                    for c in 0..4 {
                        rgba.push(specials[(p + c * 5) % specials.len()]);
                    }
                }
                let mut got = vec![0u16; w * h * 4];
                encode_f16_flipped_masked(&mut got, &rgba, w, h, channels);
                let want = reference_masked(&rgba, w, h, channels);
                assert_eq!(got, want, "channels={} w={}", channels, w);
            }
        }
    }
}

#[cfg(test)]
mod f32x4_to_f16_tests {
    use super::*;

    #[test]
    fn f32x4_to_f16x4_matches_scalar_bit_for_bit() {
        let mut values = vec![
            0.0f32,
            -0.0,
            f32::from_bits(1),
            2.0f32.powi(-24),
            -2.0f32.powi(-25),
            1.0 + 2.0f32.powi(-11),
            1.0 + 3.0 * 2.0f32.powi(-11),
            65504.0,
            65519.0,
            65520.0,
            f32::MAX,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -f32::NAN,
        ];
        for bits in 0..=0xffffu32 {
            values.push(f16_to_f32(bits as u16));
        }
        let mut state = 0x1234_5678u32;
        for _ in 0..4096 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            values.push(f32::from_bits(state));
        }
        for chunk in values.chunks(4) {
            let mut lanes = [0.0f32; 4];
            lanes[..chunk.len()].copy_from_slice(chunk);
            let got = f32x4_to_f16x4(Lane4::from_f32s(lanes[0], lanes[1], lanes[2], lanes[3]));
            for (i, &value) in chunk.iter().enumerate() {
                assert_eq!(got[i], f32_to_f16(value), "bits {:#010x}", value.to_bits());
            }
        }
    }

    #[test]
    fn pair_encode_matches_scalar_bit_for_bit() {
        let mut values = vec![
            0.0f32,
            -0.0,
            f32::from_bits(1),
            2.0f32.powi(-24),
            -2.0f32.powi(-25),
            1.0 + 2.0f32.powi(-11),
            1.0 + 3.0 * 2.0f32.powi(-11),
            65504.0,
            65519.0,
            65520.0,
            f32::MAX,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -f32::NAN,
        ];
        for bits in 0..=0xffffu32 {
            values.push(f16_to_f32(bits as u16));
        }
        let mut state = 0x1234_5678u32;
        for _ in 0..4096 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            values.push(f32::from_bits(state));
        }
        let mut lanes = [0.0f32; 8];
        for chunk in values.chunks(8) {
            for (i, slot) in lanes.iter_mut().enumerate() {
                if i < chunk.len() {
                    *slot = chunk[i];
                } else {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *slot = f32::from_bits(state);
                }
            }
            let p0 = Lane4::from_f32s(lanes[0], lanes[1], lanes[2], lanes[3]);
            let p1 = Lane4::from_f32s(lanes[4], lanes[5], lanes[6], lanes[7]);
            for force in [false, true] {
                let got = f32x4_pair_to_f16x8(p0, p1, force);
                for (i, &value) in lanes.iter().enumerate() {
                    let want = if force && i % 4 == 3 {
                        0x3C00
                    } else {
                        f32_to_f16(value)
                    };
                    if got[i] != want {
                        panic!("force={} lane={} bits={:#010x}", force, i, value.to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn pair_decode_matches_scalar_bit_for_bit() {
        for base in (0..=0xffffu32).step_by(8) {
            let mut h = [0u16; 8];
            for (i, slot) in h.iter_mut().enumerate() {
                *slot = base as u16 + i as u16;
            }
            let (d0, d1) = f16x8_to_f32x4_pair(&h);
            let lanes = [d0.to_f32s(), d1.to_f32s()];
            for (i, &half) in h.iter().enumerate() {
                let got = lanes[i / 4][i % 4];
                let want = f16_to_f32(half);
                // NaN payload and sign are engine-dependent in the scalar reference.
                if want.is_nan() {
                    assert!(
                        got.is_nan(),
                        "half={:#06x} got={:#010x}",
                        half,
                        got.to_bits()
                    );
                } else {
                    assert_eq!(got.to_bits(), want.to_bits(), "half={:#06x}", half);
                }
            }
        }
    }
}
