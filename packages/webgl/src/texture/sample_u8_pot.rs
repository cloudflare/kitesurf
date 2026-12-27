// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Hot linear U8 path for `Clamp`/`PotRepeat` axes: integer taps, no modulo, no traps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    let taps = match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let pix = pixels.get(..count).filter(|_| count != 0);
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pix) else {
        return sample_u8_general(
            pixels,
            w,
            ws.axis(),
            wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            ws.size(),
            wt.size(),
        );
    };
    blend_quad_masked(pix, w.trailing_zeros(), x, y)
}

/// `sample_u8_linear_pot_quad` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let count = w.saturating_mul(height as usize);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(ws), plain_pot_rule(wt)) {
        let x_size = Lane4::splat_f32((xb + 1) as f32);
        let y_size = Lane4::splat_f32((yb + 1) as f32);
        let taps = match (xr, yr) {
            (true, true) => fast_taps_pot_pair::<true, true>(xb, yb, x_size, y_size, u, v),
            (true, false) => fast_taps_pot_pair::<true, false>(xb, yb, x_size, y_size, u, v),
            (false, true) => fast_taps_pot_pair::<false, true>(xb, yb, x_size, y_size, u, v),
            (false, false) => fast_taps_pot_pair::<false, false>(xb, yb, x_size, y_size, u, v),
        };
        let Some((x, y)) = taps else {
            sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
            return;
        };
        let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
            sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
            return;
        };
        blend_quad_masked_into(out, q, pix, w.trailing_zeros(), x, y);
        return;
    }
    let taps = match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let Some((x, y)) = taps else {
        sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
        return;
    };
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        sample_u8_linear_pot_quad_lane_into(pixels, w, height, u, v, ws, wt, out, q);
        return;
    };
    blend_quad_masked_into(out, q, pix, w.trailing_zeros(), x, y);
}

/// Integer taps for one axis of a plain POT rule, with `REPEAT` chosen at runtime.
#[inline(always)]
pub(super) fn pot_axis_plain_bound(fl: Lane4, bound: i32, repeat: bool) -> (Tap4, Tap4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        let hi = i32x4_splat(bound);
        if repeat {
            (v128_and(i0, hi), v128_and(i1, hi))
        } else {
            let lo = i32x4_splat(0);
            (
                i32x4_min(i32x4_max(i0, lo), hi),
                i32x4_min(i32x4_max(i1, lo), hi),
            )
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fls = fl.to_f32s();
        let mut lo = [0usize; 4];
        let mut hi = [0usize; 4];
        for l in 0..4 {
            let i0 = fls[l] as i32;
            let i1 = i0.wrapping_add(1);
            if repeat {
                lo[l] = (i0 & bound) as usize;
                hi[l] = (i1 & bound) as usize;
            } else {
                lo[l] = i0.clamp(0, bound) as usize;
                hi[l] = i1.clamp(0, bound) as usize;
            }
        }
        (tap4_from_array(lo), tap4_from_array(hi))
    }
}

/// Non-mirror POT axis rule: `(is_repeat, size - 1)`; `None` for mirrored repeat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn plain_pot_rule(wrap: FastWrap) -> Option<(bool, i32)> {
    match wrap {
        FastWrap::PotRepeat(mask) => Some((true, mask)),
        FastWrap::Clamp(max) => Some((false, max)),
        FastWrap::PotMirroredRepeat(_) => None,
    }
}

/// Plain POT repeat or clamp rule of a resolved `AxisWrap`.
#[inline(always)]
pub(super) fn plain_axis_wrap(wrap: AxisWrap) -> Option<(bool, i32)> {
    match wrap {
        AxisWrap::PotRepeat(mask) => Some((true, mask)),
        AxisWrap::Clamp(max) => Some((false, max)),
        AxisWrap::NpotRepeat(_) | AxisWrap::Mirror(_) => None,
    }
}

/// Four-quad sRGB POT batch with one shared V row pair, caching decoded columns across quads.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_srgb_linear_pot_rows_4quads(
    level: &SrgbLevel<'_>,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return false;
    }
    let half = Lane4::splat_f32(0.5);
    let y = v.0[0].mul_sub(y_size, half);
    let fly = y.floor();
    if !fly.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return false;
    }
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    let shift = level.w.trailing_zeros();
    let row0 = i32x4_shl(y0, shift);
    let row1 = i32x4_shl(y1, shift);
    if !rows_uniform(row0, row1) {
        return false;
    }
    let fy = y.sub(fly);
    let (r0, r1) = (tap_lane::<0>(row0), tap_lane::<0>(row1));
    let mask = pixels.len() - 1;
    let limit = Lane4::splat_f32(1e9);
    let mut cached_xa = usize::MAX;
    let mut cached_xb = usize::MAX;
    let mut top_xa = Lane4::zero();
    let mut top_xb = Lane4::zero();
    let mut bot_xa = Lane4::zero();
    let mut bot_xb = Lane4::zero();
    let mut fallback = 0u8;
    for q in 0..4 {
        let x = u.0[q].mul_sub(x_size, half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            fallback |= 1 << q;
            continue;
        }
        let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
        if !x_taps_uniform(x0, x1) {
            fallback |= 1 << q;
            continue;
        }
        let fx = x.sub(flx);
        let (xa, xb) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
        if xa != cached_xa || xb != cached_xb {
            if xa == cached_xb {
                top_xa = top_xb;
                bot_xa = bot_xb;
            } else {
                top_xa = srgb_u8_to_lane4(pixels[(r0 | xa) & mask]);
                bot_xa = srgb_u8_to_lane4(pixels[(r1 | xa) & mask]);
            }
            top_xb = srgb_u8_to_lane4(pixels[(r0 | xb) & mask]);
            bot_xb = srgb_u8_to_lane4(pixels[(r1 | xb) & mask]);
            cached_xa = xa;
            cached_xb = xb;
        }
        let quad = srgb_blend_uniform_corners(top_xa, top_xb, bot_xa, bot_xb, fx, fy);
        write_quad_into(out, q, quad);
    }
    if fallback != 0 {
        for q in 0..4 {
            if fallback & (1 << q) == 0 {
                continue;
            }
            let Some((x, y)) =
                fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
            else {
                srgb_linear_quad_exact_into(level, u.0[q], v.0[q], out, q);
                continue;
            };
            srgb_linear_pot_color_into(level, x, y, out, q);
        }
    }
    true
}

/// sRGB linear batch for plain POT wraps, with both axis rules fixed at compile time.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_srgb_linear_pot_4quads_plain<const XR: bool, const YR: bool>(
    level: &SrgbLevel<'_>,
    x_bound: i32,
    y_bound: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (x_size, y_size) = (
        Lane4::splat_f32((x_bound + 1) as f32),
        Lane4::splat_f32((y_bound + 1) as f32),
    );
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if qm == 0xF
        && v_rows_uniform(v)
        && sample_srgb_linear_pot_rows_4quads(
            level, x_bound, y_bound, XR, YR, x_size, y_size, u, v, out,
        )
    {
        return;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let taps = fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u.0[q], v.0[q]);
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let taps = fast_taps_pot_pair_dyn(x_bound, y_bound, XR, YR, u.0[q], v.0[q]);
        let Some((x, y)) = taps else {
            srgb_linear_quad_exact_into(level, u.0[q], v.0[q], out, q);
            continue;
        };
        srgb_linear_pot_color_into(level, x, y, out, q);
    }
}

/// Integer taps for one axis of a plain POT rule, with `REPEAT` fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pot_axis_plain<const REPEAT: bool>(fl: Lane4, hi: v128) -> (Tap4, Tap4) {
    let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
    let i1 = i32x4_add(i0, i32x4_splat(1));
    if REPEAT {
        (v128_and(i0, hi), v128_and(i1, hi))
    } else {
        let lo = i32x4_splat(0);
        (
            i32x4_min(i32x4_max(i0, lo), hi),
            i32x4_min(i32x4_max(i1, lo), hi),
        )
    }
}

/// True when every lane of both floored coordinate vectors has `|fl| < limit`; integer
/// max of the magnitude bits preserves NaN and infinity as larger than any finite limit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn floors_in_range(flx: Lane4, fly: Lane4, limit: Lane4) -> bool {
    let max_bits = i32x4_max(flx.abs().0, fly.abs().0);
    Lane4(max_bits).lt(limit).mask_all()
}

/// Both axes' bilinear taps for one quad, with the wrap kinds fixed at compile time so the
/// quad loop has no per-quad rule dispatch and only one range guard for both axes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fast_taps_pot_pair<const XR: bool, const YR: bool>(
    x_bound: i32,
    y_bound: i32,
    x_size: Lane4,
    y_size: Lane4,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(x_size, half);
    let y = v.mul_sub(y_size, half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !floors_in_range(flx, fly, limit) {
        return None;
    }
    let (x0, x1) = pot_axis_plain::<XR>(flx, i32x4_splat(x_bound));
    let (y0, y1) = pot_axis_plain::<YR>(fly, i32x4_splat(y_bound));
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// True when every quad shares one V vector with equal top-row and bottom-row lane pairs.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn v_rows_uniform(v: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v0 = v.0[0].0;
        let swapped = i32x4_shuffle::<1, 0, 3, 2>(v0, v0);
        if !Lane4(i32x4_eq(v128_xor(v0, swapped), i32x4_splat(0))).mask_all() {
            return false;
        }
        let diff = v128_or(
            v128_or(v128_xor(v.0[1].0, v0), v128_xor(v.0[2].0, v0)),
            v128_xor(v.0[3].0, v0),
        );
        Lane4(i32x4_eq(diff, i32x4_splat(0))).mask_all()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v0 = v.0[0].0;
        if v0[0] != v0[1] || v0[2] != v0[3] {
            return false;
        }
        v.0[1].0 == v0 && v.0[2].0 == v0 && v.0[3].0 == v0
    }
}

/// True when all 16 lanes of `v` are bit-identical, a single-row strip.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn v_all_equal(v: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v0 = v.0[0].0;
        let splat = i32x4_shuffle::<0, 0, 0, 0>(v0, v0);
        let diff = v128_or(
            v128_or(v128_xor(v0, splat), v128_xor(v.0[1].0, v0)),
            v128_or(v128_xor(v.0[2].0, v0), v128_xor(v.0[3].0, v0)),
        );
        Lane4(i32x4_eq(diff, i32x4_splat(0))).mask_all()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v0 = v.0[0].0;
        if v0[0] != v0[1] || v0[0] != v0[2] || v0[0] != v0[3] {
            return false;
        }
        v.0[1].0 == v0 && v.0[2].0 == v0 && v.0[3].0 == v0
    }
}

/// True when every active quad's four V lanes are bit-identical, a quad-constant V.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn v_quads_constant(v: &Lane16, qm: u8) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let vq = v.0[q].0;
            let splat = i32x4_shuffle::<0, 0, 0, 0>(vq, vq);
            if !Lane4(i32x4_eq(v128_xor(vq, splat), i32x4_splat(0))).mask_all() {
                return false;
            }
        }
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let vq = v.0[q].0;
            if vq[0] != vq[1] || vq[0] != vq[2] || vq[0] != vq[3] {
                return false;
            }
        }
        true
    }
}

/// True when every quad's U lanes share vertical pairs, the layout the row-hoisted path needs.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn u_pairs_uniform_all(u: &Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        for q in 0..4 {
            let uq = u.0[q].0;
            let swapped = i32x4_shuffle::<2, 3, 0, 1>(uq, uq);
            if !Lane4(i32x4_eq(v128_xor(uq, swapped), i32x4_splat(0))).mask_all() {
                return false;
            }
        }
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        for q in 0..4 {
            let uq = u.0[q].0;
            if uq[0] != uq[2] || uq[1] != uq[3] {
                return false;
            }
        }
        true
    }
}

/// True when both pre-shifted row vectors have one value for all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn rows_uniform(row0: v128, row1: v128) -> bool {
    let s0 = i32x4_shuffle::<0, 0, 0, 0>(row0, row0);
    let s1 = i32x4_shuffle::<0, 0, 0, 0>(row1, row1);
    Lane4(v128_and(i32x4_eq(row0, s0), i32x4_eq(row1, s1))).mask_all()
}

/// True when both tap vectors have one value for all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn x_taps_uniform(x0: v128, x1: v128) -> bool {
    let s0 = i32x4_shuffle::<0, 0, 0, 0>(x0, x0);
    let s1 = i32x4_shuffle::<0, 0, 0, 0>(x1, x1);
    Lane4(v128_and(i32x4_eq(x0, s0), i32x4_eq(x1, s1))).mask_all()
}

/// True when the top and bottom lanes of both X tap vectors match.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn x_pairs_uniform(x0: v128, x1: v128) -> bool {
    let s0 = i32x4_shuffle::<2, 3, 0, 1>(x0, x0);
    let s1 = i32x4_shuffle::<2, 3, 0, 1>(x1, x1);
    Lane4(v128_and(i32x4_eq(x0, s0), i32x4_eq(x1, s1))).mask_all()
}

/// Gathers the four corner words of one POT quad from pre-shifted row bases.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn masked_taps_shifted(
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x0: v128,
    x1: v128,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let idx00 = tap_array(v128_or(row0, x0));
    let idx10 = tap_array(v128_or(row0, x1));
    let idx01 = tap_array(v128_or(row1, x0));
    let idx11 = tap_array(v128_or(row1, x1));
    let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
    let mut p00 = [0u32; 4];
    let mut p10 = [0u32; 4];
    let mut p01 = [0u32; 4];
    let mut p11 = [0u32; 4];
    for l in 0..4 {
        p00[l] = texel(idx00[l]);
        p10[l] = texel(idx10[l]);
        p01[l] = texel(idx01[l]);
        p11[l] = texel(idx11[l]);
    }
    (p00, p10, p01, p11)
}

/// Rounds four bilinear fractions to fixed-point weights using precomputed splats.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fixed_weights4_pre(f: Lane4, scale: Lane4, half: Lane4) -> Weight4 {
    let scaled = f.mul_add(scale, half);
    crate::math::trunc_i32_bounded_v128(scaled.0)
}

/// `blend_quad_masked_into` over pre-shifted row bases and a precomputed texel mask.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_quad_masked_shifted_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x: QuadAxis,
    y: QuadAxis,
    weight_scale: Lane4,
    weight_half: Lane4,
    scale: Lane4,
) {
    let (wx, wy) = (
        fixed_weights4_pre(x.2, weight_scale, weight_half),
        fixed_weights4_pre(y.2, weight_scale, weight_half),
    );
    let (p00, p10, p01, p11) = masked_taps_shifted(pixels, mask, row0, row1, x.0, x.1);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Four-quad POT linear batch for non-mirrored wraps; false when a quad leaves the fast range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_4quads_plain<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    // Derive the tap and weight splats from the finite runtime size so the callee keeps
    // them in stack slots instead of rematerializing `v128.const` each quad.
    let zeroish = x_size.mul(Lane4::splat_f32(0.0));
    let (x_hi, y_hi, limit, neg_half, weight_scale, weight_half) = (
        i32x4_splat(x_bound),
        i32x4_splat(y_bound),
        zeroish.add(Lane4::splat_f32(1e9)),
        zeroish.sub(Lane4::splat_f32(0.5)),
        zeroish.add(Lane4::splat_f32(256.0)),
        zeroish.add(Lane4::splat_f32(0.5)),
    );
    sample_u8_linear_pot_4quads_plain_scaled::<XR, YR>(
        pix,
        x_hi,
        y_hi,
        limit,
        neg_half,
        weight_scale,
        weight_half,
        x_size,
        y_size,
        u,
        v,
        qm,
        out,
    )
}

/// Integer taps for one axis of a plain POT rule using a precomputed `1` splat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_axis_plain_pre<const REPEAT: bool>(fl: Lane4, hi: v128, one: v128) -> (Tap4, Tap4) {
    let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
    let i1 = i32x4_add(i0, one);
    if REPEAT {
        (v128_and(i0, hi), v128_and(i1, hi))
    } else {
        let lo = i32x4_splat(0);
        (
            i32x4_min(i32x4_max(i0, lo), hi),
            i32x4_min(i32x4_max(i1, lo), hi),
        )
    }
}

/// Four-quad POT linear batch over caller-hoisted tap constants and row multiplier.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_4quads_plain_scaled<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_hi: v128,
    y_hi: v128,
    limit: Lane4,
    neg_half: Lane4,
    weight_scale: Lane4,
    weight_half: Lane4,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    // A power-of-two length proves `(index & mask) < pix.len()` for every texel
    // gather, so LLVM drops the bounds checks and their spill burst. Empty declines.
    if !pix.len().is_power_of_two() {
        return false;
    }
    let mask = pix.len() - 1;
    let one = i32x4_splat(1);
    let scale = Lane4::splat_f32(INV_255_65536);
    // POT axes have `x_hi == w - 1` with `w` a power of two, so the row stride is
    // `1 << w_shift`. Hoisting that shift out of the quad loop replaces two vector
    // multiplies per quad with single-lane shifts, bit for bit.
    let x_last = i32x4_extract_lane::<0>(x_hi) as u32;
    let w_shift = x_last.wrapping_add(1).trailing_zeros();
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let x = u.0[q].mul_add(x_size, neg_half);
        let y = v.0[q].mul_add(y_size, neg_half);
        let (flx, fly) = (x.floor(), y.floor());
        if !floors_in_range(flx, fly, limit) {
            return false;
        }
        let (x0, x1) = pot_axis_plain_pre::<XR>(flx, x_hi, one);
        let (y0, y1) = pot_axis_plain_pre::<YR>(fly, y_hi, one);
        let x_axis = (x0, x1, x.sub(flx));
        let y_axis = (y0, y1, y.sub(fly));
        let row0 = i32x4_shl(y_axis.0, w_shift);
        let row1 = i32x4_shl(y_axis.1, w_shift);
        blend_quad_masked_shifted_into(
            out,
            q,
            pix,
            mask,
            row0,
            row1,
            x_axis,
            y_axis,
            weight_scale,
            weight_half,
            scale,
        );
    }
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 {
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let Some(pix) = pixels.get(..count) else {
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(ws), plain_pot_rule(wt)) {
        let x_size = Lane4::splat_f32((xb + 1) as f32);
        let y_size = Lane4::splat_f32((yb + 1) as f32);
        macro_rules! plain {
            ($xr:literal, $yr:literal) => {
                sample_u8_linear_pot_4quads_plain::<$xr, $yr>(
                    pix, xb, yb, x_size, y_size, u, v, qm, out,
                )
            };
        }
        let ok = match (xr, yr) {
            (true, true) => plain!(true, true),
            (true, false) => plain!(true, false),
            (false, true) => plain!(false, true),
            (false, false) => plain!(false, false),
        };
        if ok {
            return;
        }
        sample_u8_linear_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    sample_u8_linear_pot_4quads_mirror(pix, w, h, ws, wt, u, v, qm, out);
}

/// Cold POT linear batch for mirrored wraps; mirrors and huge UVs keep the exact wrap.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_4quads_mirror(
    pix: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: FastWrap,
    wt: FastWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::new(ws), TapRule::new(wt));
    let w_shift = w.trailing_zeros();
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q])) else {
            sample_u8_linear_pot_4quads_short(pix, w, h, ws, wt, u, v, qm, out);
            return;
        };
        blend_quad_masked_into(out, q, pix, w_shift, x, y);
    }
}

/// Packed RGBA8 POT linear batch for non-mirrored wraps; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_packed_pot_4quads_plain<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    sample_u8_packed_pot_4quads_generic::<XR, YR>(
        pix, x_bound, y_bound, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
    )
}

/// Generic POT packed batch shared by the plain and fallback packed entries.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_packed_pot_4quads_generic<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    if pix.is_empty() {
        return false;
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u.0[q], v.0[q])
        else {
            return false;
        };
        let (p00, p10, p01, p11) = masked_taps(pix, w_shift, x, y);
        let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
        let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx, wy);
        let px = pack_bilerp_quad_i32(ch, alpha_mask);
        let base = q * 4;
        out[base] = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        out[base + 1] = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        out[base + 2] = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        out[base + 3] = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
    }
    true
}

/// One bound 2D sample unit resolved once for a run of taps that share a sampler, so a
/// multi-tap kernel skips the level, filter, wrap and buffer dispatch on every tap.
#[derive(Clone, Copy)]
pub struct Fast2DUnit<'a> {
    pub(super) pixels: &'a [[u8; 4]],
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) ws: FastWrap,
    pub(super) wt: FastWrap,
    pub(super) nearest: bool,
    pub(super) y_flipped: bool,
}

/// Resolves a bound unit to the widest 4-quad POT kernel a tap run can reuse, linear or
/// nearest. The conditions mirror [`sample_2d_16_bound`] exactly; anything else keeps
/// the general path.
pub fn resolve_fast_2d<'a>(tex: &'a Texture, state: &SamplerState) -> Option<Fast2DUnit<'a>> {
    let (levels, dims) = tex.level_window(0, state)?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return None;
    }
    let level = levels.first()?;
    let single = state.mip_filter == MipFilterMode::None || levels.len() <= 1;
    if !single || state.min_filter != state.mag_filter {
        return None;
    }
    let nearest = state.min_filter == FilterMode::Nearest;
    if nearest
        && (state.mip_filter != MipFilterMode::None
            || tex.target != TextureTarget::Tex2D
            || level.format != TexFormat::Rgba8)
    {
        return None;
    }
    if level.is_srgb() || (!nearest && level.y_flipped()) {
        return None;
    }
    let pot = pot_u8_linear(level, state)?;
    if nearest
        && (matches!(pot.ws, FastWrap::PotMirroredRepeat(_))
            || matches!(pot.wt, FastWrap::PotMirroredRepeat(_)))
    {
        return None;
    }
    let count = (pot.w as usize).saturating_mul(pot.h as usize);
    let pixels = pot.pixels.get(..count)?;
    Some(Fast2DUnit {
        pixels,
        w: pot.w,
        h: pot.h,
        ws: pot.ws,
        wt: pot.wt,
        nearest,
        y_flipped: level.y_flipped(),
    })
}

impl Fast2DUnit<'_> {
    /// Samples each live quad of a 16-lane batch, on the kernel
    /// [`sample_2d_16_bound`] would have reached after its own dispatch.
    pub fn sample_into(&self, u: &Lane16, v: &Lane16, active: &Lane16, out: &mut [Lane16; 4]) {
        // The same quad-mask contract `sample_2d_16_bound` uses, so a dead batch leaves `out`
        // untouched exactly as it does there.
        let qm = if active.mask_all() {
            0xF
        } else {
            let qm = active_mask(active);
            if qm == 0 {
                return;
            }
            clear_inactive_mask(qm, out);
            qm
        };
        if self.nearest {
            if self.y_flipped {
                self.sample_nearest_flipped_into(u, v, qm, out);
            } else {
                sample_u8_nearest_pot_4quads(
                    self.pixels,
                    self.w,
                    self.h,
                    self.ws,
                    self.wt,
                    u,
                    v,
                    qm,
                    out,
                );
            }
            return;
        }
        sample_u8_linear_pot_4quads(self.pixels, self.w, self.h, self.ws, self.wt, u, v, qm, out);
    }

    /// Nearest POT batch for a top-down level, flipping `v` before the shared kernel.
    #[inline(never)]
    fn sample_nearest_flipped_into(&self, u: &Lane16, v: &Lane16, qm: u8, out: &mut [Lane16; 4]) {
        let v_flipped = Lane16::splat_f32(1.0).sub(*v);
        sample_u8_nearest_pot_4quads(
            self.pixels,
            self.w,
            self.h,
            self.ws,
            self.wt,
            u,
            &v_flipped,
            qm,
            out,
        );
    }

    /// Samples each live quad straight into packed RGBA8 pixels `out[q * 4..q * 4 + 4]`,
    /// matching `sample_into` plus `pack_rgba8_quad` with `alpha_byte` ORed into alpha.
    /// Returns false for nearest, flipped, or mirrored wraps and UVs past the fast tap range;
    /// `out` is then unspecified and the caller falls back to `sample_into`.
    pub fn sample_u8_packed_4quads(
        &self,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        alpha_byte: u8,
        out: &mut [[u8; 4]; 16],
    ) -> bool {
        if qm == 0 {
            return true;
        }
        if self.nearest
            || self.y_flipped
            || matches!(self.ws, FastWrap::PotMirroredRepeat(_))
            || matches!(self.wt, FastWrap::PotMirroredRepeat(_))
        {
            return false;
        }
        let zero_px = [0, 0, 0, alpha_byte];
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                let base = q * 4;
                out[base] = zero_px;
                out[base + 1] = zero_px;
                out[base + 2] = zero_px;
                out[base + 3] = zero_px;
            }
        }
        let w_shift = self.w.trailing_zeros();
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let (Some((xr, xb)), Some((yr, yb))) =
                (plain_pot_rule(self.ws), plain_pot_rule(self.wt))
            else {
                return false;
            };
            let alpha_mask = i32x4_shl(i32x4_splat(alpha_byte as i32), 24);
            let x_size = Lane4::splat_f32((xb + 1) as f32);
            let y_size = Lane4::splat_f32((yb + 1) as f32);
            macro_rules! packed {
                ($xr:literal, $yr:literal) => {
                    sample_u8_packed_pot_4quads_plain::<$xr, $yr>(
                        self.pixels,
                        xb,
                        yb,
                        w_shift,
                        x_size,
                        y_size,
                        u,
                        v,
                        qm,
                        alpha_mask,
                        out,
                    )
                };
            }
            match (xr, yr) {
                (true, true) => packed!(true, true),
                (true, false) => packed!(true, false),
                (false, true) => packed!(false, true),
                (false, false) => packed!(false, false),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let (rs, rt) = (TapRule::new(self.ws), TapRule::new(self.wt));
            for q in 0..4 {
                if qm & (1 << q) == 0 {
                    continue;
                }
                let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q]))
                else {
                    return false;
                };
                let (p00, p10, p01, p11) = masked_taps(self.pixels, w_shift, x, y);
                let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
                let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
                let ch: [[i32; 4]; 4] = core::array::from_fn(|c| px[c].to_f32s().map(|f| f as i32));
                let base = q * 4;
                for l in 0..4 {
                    out[base + l] = [
                        round_bilerp_channel_i32(ch[0][l]),
                        round_bilerp_channel_i32(ch[1][l]),
                        round_bilerp_channel_i32(ch[2][l]),
                        round_bilerp_channel_i32(ch[3][l]) | alpha_byte,
                    ];
                }
            }
            true
        }
    }

    /// Direct scanline blit for an axis-aligned affine POT bilinear rect (`guy == 0, gvx == 0`),
    /// writing RGBA8 four pixels at a time straight into `dst` (`dst_stride` px per row).
    /// `alpha_byte` replaces the output alpha channel (0 or 255).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn blit_axis_aligned_rgba8_rows(
        &self,
        dst: &mut [u8],
        dst_stride: usize,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        gux: Lane4,
        guc: Lane4,
        gvy: Lane4,
        gvc: Lane4,
        alpha_byte: u8,
    ) -> bool {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            if self.nearest
                || self.y_flipped
                || self.pixels.is_empty()
                || x0 < 0
                || y0 < 0
                || x1 <= x0
                || y1 <= y0
                || self.w > 65535
                || self.h > 65535
            {
                return false;
            }
            let (Some((xr, xb)), Some((yr, yb))) =
                (plain_pot_rule(self.ws), plain_pot_rule(self.wt))
            else {
                return false;
            };
            let span_w = (x1 - x0) as usize;
            if span_w < 4 || (span_w & 3) != 0 {
                return false;
            }
            let w_shift = self.w.trailing_zeros();
            let alpha_mask = i32x4_shl(i32x4_splat(alpha_byte as i32), 24);
            let x_size = Lane4::splat_f32((xb + 1) as f32);
            let y_size = Lane4::splat_f32((yb + 1) as f32);
            macro_rules! blit {
                ($xr:literal, $yr:literal) => {
                    blit_axis_aligned_pot_impl::<$xr, $yr>(
                        self.pixels,
                        xb,
                        yb,
                        w_shift,
                        x_size,
                        y_size,
                        dst,
                        dst_stride,
                        x0,
                        y0,
                        x1,
                        y1,
                        gux,
                        guc,
                        gvy,
                        gvc,
                        alpha_mask,
                    )
                };
            }
            match (xr, yr) {
                (true, true) => blit!(true, true),
                (true, false) => blit!(true, false),
                (false, true) => blit!(false, true),
                (false, false) => blit!(false, false),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let _ = (
                dst, dst_stride, x0, y0, x1, y1, gux, guc, gvy, gvc, alpha_byte,
            );
            false
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_axis_aligned_pot_impl<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    w_shift: u32,
    x_size: Lane4,
    y_size: Lane4,
    dst: &mut [u8],
    dst_stride: usize,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    gux: Lane4,
    guc: Lane4,
    gvy: Lane4,
    gvc: Lane4,
    alpha_mask: v128,
) -> bool {
    let row_bytes = dst_stride * 4;
    let x_byte = (x0 as usize) * 4;
    let span_bytes = (x1 - x0) as usize * 4;
    let offsets = Lane4::from_f32s(0.5, 1.5, 2.5, 3.5);
    for y in y0..y1 {
        let v = gvy.mul_add(Lane4::splat_f32(y as f32 + 0.5), gvc);
        let dst_off = (y as usize) * row_bytes + x_byte;
        let Some(dst_row) = dst.get_mut(dst_off..dst_off + span_bytes) else {
            return false;
        };
        let (dst_chunks, _) = dst_row.as_chunks_mut::<16>();
        for (c, dst_slot) in dst_chunks.iter_mut().enumerate() {
            let xs = Lane4::splat_f32((x0 + (c as i32) * 4) as f32).add(offsets);
            let u = gux.mul_add(xs, guc);
            let Some((x, ty)) =
                fast_taps_pot_pair::<XR, YR>(x_bound, y_bound, x_size, y_size, u, v)
            else {
                return false;
            };
            let (p00, p10, p01, p11) = masked_taps(pix, w_shift, x, ty);
            let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(ty.2));
            let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx, wy);
            let px = pack_bilerp_quad_i32(ch, alpha_mask);
            let lo = core::arch::wasm32::u64x2_extract_lane::<0>(px).to_le_bytes();
            let hi = core::arch::wasm32::u64x2_extract_lane::<1>(px).to_le_bytes();
            dst_slot[0..8].copy_from_slice(&lo);
            dst_slot[8..16].copy_from_slice(&hi);
        }
    }
    true
}

#[cfg(test)]
mod fast_unit_tests {
    use super::*;
    use crate::shader::ir::TextureSampler;

    fn unit_texture(w: u32, h: u32) -> Texture {
        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                bytes.extend_from_slice(&[
                    (x * 37 + y * 11 + 1) as u8,
                    (y * 53 + x * 7 + 3) as u8,
                    (x * y + 5) as u8,
                    255u32.wrapping_sub(x * 3) as u8,
                ]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    fn active_from_bits(bits: u16) -> Lane16 {
        if bits == u16::MAX {
            return Lane16::all_ones();
        }
        Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(core::array::from_fn(|l| {
                if bits & (1 << (q * 4 + l)) != 0 {
                    u32::MAX
                } else {
                    0
                }
            }))
        }))
    }

    /// Nearest POT units reproduce `BoundSamplers::sample_2d_16` bit for bit across wraps,
    /// out-of-range coordinates, partial active masks and both row orientations.
    #[test]
    fn fast_2d_unit_nearest_pot_matches_bound_sample() {
        let coords = [
            -1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5, -2.75, 4.25, 0.499,
            0.501, -0.001, 1.999,
        ];
        let u = Lane16::from_array(coords);
        let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 5 + 3) % coords.len()]));
        let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
        let masks = [u16::MAX, 0x3653, 0x0F0F, 0x0001];
        for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (8, 2), (2, 8), (16, 16)] {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    for &flipped in &[false, true] {
                        let mut tex = unit_texture(w, h);
                        if flipped {
                            tex.faces[0][0].set_y_flipped(true);
                        }
                        let state = SamplerState {
                            min_filter: FilterMode::Nearest,
                            mag_filter: FilterMode::Nearest,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let unit =
                            resolve_fast_2d(&tex, &state).expect("nearest POT unit resolves");
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        for &bits in &masks {
                            let active = active_from_bits(bits);
                            let mut got = [Lane16::splat_f32(9.0); 4];
                            let mut want = [Lane16::splat_f32(9.0); 4];
                            unit.sample_into(&u, &v, &active, &mut got);
                            bound.sample_2d_16(0, &u, &v, &active, &mut want);
                            for ch in 0..4 {
                                for q in 0..4 {
                                    assert_eq!(
                                        got[ch].0[q].to_bits(),
                                        want[ch].0[q].to_bits(),
                                        "{w}x{h} {wrap_s:?} {wrap_t:?} flipped={flipped} \
                                         mask={bits:#06x} ch={ch} q={q}"
                                    );
                                }
                            }
                            if bits == u16::MAX {
                                for q in 0..4 {
                                    let scalar = tex.sample_2d(&state, u.0[q], v.0[q]);
                                    for ch in 0..4 {
                                        assert_eq!(
                                            got[ch].0[q].to_bits(),
                                            scalar[ch].to_bits(),
                                            "{w}x{h} {wrap_s:?} {wrap_t:?} \
                                             flipped={flipped} ch={ch} q={q}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // Negative controls: mirrored repeat, dual filters, mip filters and NPOT keep the
        // general path rather than resolving a nearest unit.
        let tex = unit_texture(4, 4);
        let mut nearest = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        nearest.wrap_s = WrapMode::MirroredRepeat;
        assert!(resolve_fast_2d(&tex, &nearest).is_none());
        nearest.wrap_s = WrapMode::Repeat;
        nearest.mag_filter = FilterMode::Linear;
        assert!(resolve_fast_2d(&tex, &nearest).is_none());
        nearest.mag_filter = FilterMode::Nearest;
        nearest.mip_filter = MipFilterMode::Nearest;
        assert!(resolve_fast_2d(&tex, &nearest).is_none());
        let npot = unit_texture(6, 6);
        nearest.mip_filter = MipFilterMode::None;
        assert!(resolve_fast_2d(&npot, &nearest).is_none());
    }
}

#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
mod tests {
    use super::*;

    fn test_pixels(w: usize, h: usize) -> Vec<[u8; 4]> {
        let mut pix = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                pix.push([
                    (x * 37 + y * 11 + 1) as u8,
                    (y * 53 + x * 7 + 3) as u8,
                    (x * y + 5) as u8,
                    255usize.wrapping_sub(x * 3) as u8,
                ]);
            }
        }
        pix
    }

    fn test_texture(w: u32, h: u32) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[
                    (x * 37 + y * 11 + 1) as u8,
                    (y * 53 + x * 7 + 3) as u8,
                    (x * y + 5) as u8,
                    255u32.wrapping_sub(x * 3) as u8,
                ]);
            }
        }
        tex.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&data),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    fn uniform_v(vt: f32, vb: f32) -> Lane16 {
        let vq = Lane4::from_f32s(vt, vt, vb, vb);
        Lane16([vq; 4])
    }

    fn u_quads(w: usize, xs: [[f32; 4]; 4]) -> Lane16 {
        let scale = 1.0 / w as f32;
        Lane16(core::array::from_fn(|q| {
            let [a, b, c, d] = xs[q];
            Lane4::from_f32s(
                (a + 0.5) * scale,
                (b + 0.5) * scale,
                (c + 0.5) * scale,
                (d + 0.5) * scale,
            )
        }))
    }

    /// `x_taps_uniform` needs both tap vectors uniform, rejecting either mismatch.
    #[test]
    fn x_taps_uniform_rejects_mismatched_lanes() {
        let ones = i32x4_splat(1);
        let threes = i32x4_splat(3);
        let mixed = i32x4(1, 2, 1, 2);
        assert!(x_taps_uniform(ones, threes));
        assert!(!x_taps_uniform(mixed, threes));
        assert!(!x_taps_uniform(ones, mixed));
        assert!(!x_taps_uniform(mixed, mixed));
    }

    /// Partial quad masks and plain dispatch keep the generic output bit for bit.
    #[test]
    fn packed_pot_plain_partial_qm_matches_generic() {
        let (w, h) = (16usize, 16usize);
        let pix = test_pixels(w, h);
        let step = 1.0 / 15.0;
        let u = u_quads(
            w,
            [
                [2.2, 2.2 + step, 2.2, 2.2 + step],
                [2.9, 2.9 + step, 2.9, 2.9 + step],
                [3.1, 3.1 + step, 3.1, 3.1 + step],
                [3.3, 3.3 + step, 3.3, 3.3 + step],
            ],
        );
        let v = uniform_v((2.2 + 0.5) / h as f32, (2.2 + step + 0.5) / h as f32);
        let (x_bound, y_bound) = (w as i32 - 1, h as i32 - 1);
        let (x_size, y_size) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
        let w_shift = w.trailing_zeros();
        let alpha_mask = i32x4_shl(i32x4_splat(0xFF), 24);
        for qm in [0xFu8, 0b0101, 0b1010, 0b0001] {
            let mut got = [[7u8; 4]; 16];
            let mut want = [[7u8; 4]; 16];
            let ok = sample_u8_packed_pot_4quads_plain::<false, false>(
                &pix, x_bound, y_bound, w_shift, x_size, y_size, &u, &v, qm, alpha_mask, &mut got,
            );
            let generic_ok = sample_u8_packed_pot_4quads_generic::<false, false>(
                &pix, x_bound, y_bound, w_shift, x_size, y_size, &u, &v, qm, alpha_mask, &mut want,
            );
            assert_eq!(ok, generic_ok, "qm {qm:#x}");
            assert_eq!(got, want, "qm {qm:#x}");
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    continue;
                }
                let base = q * 4;
                assert_eq!(
                    &got[base..base + 4],
                    &[[7u8; 4]; 4],
                    "inactive quad {q} untouched for qm {qm:#x}"
                );
            }
        }
    }

    /// Packed wraps match the linear sampler; mirrored repeat declines the packed path.
    #[test]
    fn packed_pot_wrap_modes_match_linear_and_mirror_declines() {
        let (w, h) = (16u32, 16u32);
        let tex = test_texture(w, h);
        let step = 1.0 / 15.0;
        let u = u_quads(
            w as usize,
            [
                [2.2, 2.2 + step, 2.2, 2.2 + step],
                [2.9, 2.9 + step, 2.9, 2.9 + step],
                [3.1, 3.1 + step, 3.1, 3.1 + step],
                [15.2, 15.2 + step, 15.2, 15.2 + step],
            ],
        );
        let v = uniform_v((2.2 + 0.5) / h as f32, (2.2 + step + 0.5) / h as f32);
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            let state = SamplerState {
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
            let mut packed = [[9u8; 4]; 16];
            let ok = unit.sample_u8_packed_4quads(&u, &v, 0xF, 0xFF, &mut packed);
            if wrap == WrapMode::MirroredRepeat {
                assert!(!ok, "mirror must decline the packed path");
                continue;
            }
            assert!(ok, "{wrap:?} packed");
            let mut sampled = [Lane16::splat_f32(7.0); 4];
            unit.sample_into(&u, &v, &Lane16::all_ones(), &mut sampled);
            let mut want = [[0u8; 4]; 16];
            for q in 0..4 {
                let [p0, p1, p2, p3] = Lane4::pack_rgba8_quad(
                    sampled[0].0[q],
                    sampled[1].0[q],
                    sampled[2].0[q],
                    sampled[3].0[q],
                );
                let base = q * 4;
                want[base] = [p0[0], p0[1], p0[2], p0[3] | 0xFF];
                want[base + 1] = [p1[0], p1[1], p1[2], p1[3] | 0xFF];
                want[base + 2] = [p2[0], p2[1], p2[2], p2[3] | 0xFF];
                want[base + 3] = [p3[0], p3[1], p3[2], p3[3] | 0xFF];
            }
            assert_eq!(packed, want, "{wrap:?}");
        }
    }

    fn strip_u_1080p(qx: usize) -> Lane16 {
        u_quads(
            1920,
            core::array::from_fn(|q| {
                let x0 = (qx + 2 * q) as f32;
                [x0, x0 + 1.0, x0, x0 + 1.0]
            }),
        )
    }

    /// Packed dispatch reproduces `sample_into` plus pack on 1080p strips.
    #[test]
    fn packed_pot_1080p_dispatch_matches_sample_into() {
        let tex = test_texture(128, 128);
        let row_pairs = [(0usize, 1usize), (3, 4)];
        for &qx in &[0usize, 8, 16, 24, 48, 80, 1912] {
            let u = strip_u_1080p(qx);
            for &(y0, y1) in &row_pairs {
                let v = uniform_v((y0 as f32 + 0.5) / 1080.0, (y1 as f32 + 0.5) / 1080.0);
                for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                    let state = SamplerState {
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
                    for alpha_byte in [0u8, 0xFF] {
                        let mut packed = [[9u8; 4]; 16];
                        assert!(
                            unit.sample_u8_packed_4quads(&u, &v, 0xF, alpha_byte, &mut packed),
                            "qx={qx} wrap={wrap:?}"
                        );
                        let mut sampled = [Lane16::splat_f32(7.0); 4];
                        unit.sample_into(&u, &v, &Lane16::all_ones(), &mut sampled);
                        let mut want = [[0u8; 4]; 16];
                        for q in 0..4 {
                            let [p0, p1, p2, p3] = Lane4::pack_rgba8_quad(
                                sampled[0].0[q],
                                sampled[1].0[q],
                                sampled[2].0[q],
                                sampled[3].0[q],
                            );
                            let base = q * 4;
                            want[base] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
                            want[base + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
                            want[base + 2] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
                            want[base + 3] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
                        }
                        assert_eq!(
                            packed, want,
                            "qx={qx} y={y0} wrap={wrap:?} alpha={alpha_byte:#x}"
                        );
                    }
                }
            }
        }
    }
}
