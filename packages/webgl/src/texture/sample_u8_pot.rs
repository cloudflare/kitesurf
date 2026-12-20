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

/// Bilinear taps for one `CLAMP_TO_EDGE` POT axis from its floored coordinate.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_clamp_taps(fl: Lane4, hi: v128, size: Lane4) -> (Tap4, Tap4) {
    let zero = Lane4::splat_f32(0.0);
    let i0f = size.min(zero.max(fl));
    let i0 = i32x4_min(crate::math::trunc_i32_bounded_v128(i0f.0), hi);
    let i1_next = i32x4_min(i32x4_add(i0, i32x4_splat(1)), hi);
    let huge = fl.ge(Lane4::splat_f32(9_223_372_036_854_775_808.0));
    let i1 = lane_select_i32(i32x4_splat(0), i1_next, fl.lt(zero).or(huge).0);
    (i0, i1)
}

/// Bilinear taps for one `CLAMP_TO_EDGE` POT axis, matching `clamp_linear_taps`
/// bit for bit while reusing the caller's precomputed `size` and `max` splats.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_clamp_axis(c: Lane4, hi: v128, size: Lane4) -> QuadAxis {
    let x = c.mul_sub(size, Lane4::splat_f32(0.5));
    let fl = x.floor();
    let fr = x.sub(fl);
    let (i0, i1) = pot_clamp_taps(fl, hi, size);
    (i0, i1, fr)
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

/// True when all 16 lanes of `v` are bit-identical, the VRS scanline strip layout.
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

/// True when every active quad's four V lanes are bit-identical, the VRS strip layout.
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

/// True when both pre-shifted row vectors have equal top-row and bottom-row pairs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn rows_paired(row0: v128, row1: v128) -> bool {
    let s0 = i32x4_shuffle::<1, 0, 3, 2>(row0, row0);
    let s1 = i32x4_shuffle::<1, 0, 3, 2>(row1, row1);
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

/// Gathers the four corner words of one quad from pre-shifted row bases and X taps.
/// Uniform X taps share each corner across lanes, so magnified strips gather 4 or 8
/// texels instead of 16.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn masked_taps_rows<const ROWS_SAME: bool>(
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x0: v128,
    x1: v128,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
    if x_taps_uniform(x0, x1) {
        let xa = tap_lane::<0>(x0);
        let xb = tap_lane::<0>(x1);
        if ROWS_SAME {
            let r0 = tap_lane::<0>(row0);
            let r1 = tap_lane::<0>(row1);
            let t00 = texel(r0 | xa);
            let t10 = texel(r0 | xb);
            let t01 = texel(r1 | xa);
            let t11 = texel(r1 | xb);
            return ([t00; 4], [t10; 4], [t01; 4], [t11; 4]);
        }
        let (r0t, r0b) = (tap_lane::<0>(row0), tap_lane::<2>(row0));
        let (r1t, r1b) = (tap_lane::<0>(row1), tap_lane::<2>(row1));
        let (t00t, t00b) = (texel(r0t | xa), texel(r0b | xa));
        let (t10t, t10b) = (texel(r0t | xb), texel(r0b | xb));
        let (t01t, t01b) = (texel(r1t | xa), texel(r1b | xa));
        let (t11t, t11b) = (texel(r1t | xb), texel(r1b | xb));
        return (
            [t00t, t00t, t00b, t00b],
            [t10t, t10t, t10b, t10b],
            [t01t, t01t, t01b, t01b],
            [t11t, t11t, t11b, t11b],
        );
    }
    let idx00 = tap_array(v128_or(row0, x0));
    let idx10 = tap_array(v128_or(row0, x1));
    let idx01 = tap_array(v128_or(row1, x0));
    let idx11 = tap_array(v128_or(row1, x1));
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

/// Resolves the shared V taps, row bases and vertical weight of a constant-V POT strip.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pot_v_rows<const YR: bool>(
    v: &Lane16,
    y_bound: i32,
    w_shift: u32,
    y_size: Lane4,
) -> Option<(v128, v128, v128)> {
    let half = Lane4::splat_f32(0.5);
    let y = v.0[0].mul_sub(y_size, half);
    let fly = y.floor();
    if !fly.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (y0, y1) = pot_axis_plain::<YR>(fly, i32x4_splat(y_bound));
    Some((
        i32x4_shl(y0, w_shift),
        i32x4_shl(y1, w_shift),
        fixed_weights4(y.sub(fly)),
    ))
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

/// `blend_quad_masked_shifted_into` over already weighted X and Y fixed-point taps.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_shifted_weighted_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x0: v128,
    x1: v128,
    wx: Weight4,
    wy: Weight4,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = masked_taps_shifted(pixels, mask, row0, row1, x0, x1);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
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
) {
    let scale = Lane4::splat_f32(INV_255_65536);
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
    w_shift: u32,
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
    let call_rows = v_rows_uniform(v);
    let (x_hi, y_hi, row_scale, limit, neg_half, weight_scale, weight_half) = (
        i32x4_splat(x_bound),
        i32x4_splat(y_bound),
        i32x4_splat(1 << w_shift),
        zeroish.add(Lane4::splat_f32(1e9)),
        zeroish.sub(Lane4::splat_f32(0.5)),
        zeroish.add(Lane4::splat_f32(256.0)),
        zeroish.add(Lane4::splat_f32(0.5)),
    );
    if call_rows {
        return sample_u8_linear_pot_rows_scaled::<XR, YR>(
            pix,
            x_hi,
            y_hi,
            row_scale,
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
        );
    }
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
    if pix.is_empty() {
        return false;
    }
    let mask = pix.len() - 1;
    let one = i32x4_splat(1);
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
        // POT axes have `x_hi == w - 1`, so `x_hi + one` is the row stride `w`.
        let row_scale = i32x4_add(x_hi, one);
        let row0 = i32x4_mul(y_axis.0, row_scale);
        let row1 = i32x4_mul(y_axis.1, row_scale);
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
        );
    }
    true
}

/// Constant-V linear batch: resolves the V taps, row bases and vertical weight once.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_rows_scaled<const XR: bool, const YR: bool>(
    pix: &[[u8; 4]],
    x_hi: v128,
    y_hi: v128,
    row_scale: v128,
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
    if pix.is_empty() {
        return false;
    }
    if qm & 0xF == 0 {
        return true;
    }
    let mask = pix.len() - 1;
    let one = i32x4_splat(1);
    let y = v.0[0].mul_add(y_size, neg_half);
    let fly = y.floor();
    if !fly.abs().lt(limit).mask_all() {
        return false;
    }
    let (y0, y1) = pot_axis_plain_pre::<YR>(fly, y_hi, one);
    let row0 = i32x4_mul(y0, row_scale);
    let row1 = i32x4_mul(y1, row_scale);
    let wy = fixed_weights4_pre(y.sub(fly), weight_scale, weight_half);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let x = u.0[q].mul_add(x_size, neg_half);
        let flx = x.floor();
        if !flx.abs().lt(limit).mask_all() {
            return false;
        }
        let (x0, x1) = pot_axis_plain_pre::<XR>(flx, x_hi, one);
        let wx = fixed_weights4_pre(x.sub(flx), weight_scale, weight_half);
        blend_shifted_weighted_into(out, q, pix, mask, row0, row1, x0, x1, wx, wy);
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
        let w_shift = w.trailing_zeros();
        let ok = match (xr, yr) {
            (true, true) => sample_u8_linear_pot_4quads_plain::<true, true>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (true, false) => sample_u8_linear_pot_4quads_plain::<true, false>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (false, true) => sample_u8_linear_pot_4quads_plain::<false, true>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
            (false, false) => sample_u8_linear_pot_4quads_plain::<false, false>(
                pix, xb, yb, w_shift, x_size, y_size, u, v, qm, out,
            ),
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

/// Gathers the four corner words of one quad whose row bases are scalar, from the two row
/// slices. Uniform X taps share each corner across lanes, so magnified strips gather 4 or 8
/// texels instead of 16.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn masked_taps_rows_same_v(
    r0_row: &[[u8; 4]],
    r1_row: &[[u8; 4]],
    x0: v128,
    x1: v128,
) -> [v128; 4] {
    let m0 = r0_row.len() - 1;
    let m1 = r1_row.len() - 1;
    let texel0 = |index: usize| u32::from_le_bytes(r0_row[index & m0]);
    let texel1 = |index: usize| u32::from_le_bytes(r1_row[index & m1]);
    if x_taps_uniform(x0, x1) {
        let xa = tap_lane::<0>(x0);
        let xb = tap_lane::<0>(x1);
        let t00 = texel0(xa) as i32;
        let t10 = texel0(xb) as i32;
        let t01 = texel1(xa) as i32;
        let t11 = texel1(xb) as i32;
        return [
            i32x4_splat(t00),
            i32x4_splat(t10),
            i32x4_splat(t01),
            i32x4_splat(t11),
        ];
    }
    if x_pairs_uniform(x0, x1) {
        let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<1>(x0));
        let (xb0, xb1) = (tap_lane::<0>(x1), tap_lane::<1>(x1));
        let (r0a, r0b) = (texel0(xa0), texel0(xa1));
        let (r0c, r0d) = (texel0(xb0), texel0(xb1));
        let (r1a, r1b) = (texel1(xa0), texel1(xa1));
        let (r1c, r1d) = (texel1(xb0), texel1(xb1));
        return [
            u32x4(r0a, r0b, r0a, r0b),
            u32x4(r0c, r0d, r0c, r0d),
            u32x4(r1a, r1b, r1a, r1b),
            u32x4(r1c, r1d, r1c, r1d),
        ];
    }
    let (a0, a1, a2, a3) = (
        tap_lane::<0>(x0),
        tap_lane::<1>(x0),
        tap_lane::<2>(x0),
        tap_lane::<3>(x0),
    );
    let (b0, b1, b2, b3) = (
        tap_lane::<0>(x1),
        tap_lane::<1>(x1),
        tap_lane::<2>(x1),
        tap_lane::<3>(x1),
    );
    [
        u32x4(texel0(a0), texel0(a1), texel0(a2), texel0(a3)),
        u32x4(texel0(b0), texel0(b1), texel0(b2), texel0(b3)),
        u32x4(texel1(a0), texel1(a1), texel1(a2), texel1(a3)),
        u32x4(texel1(b0), texel1(b1), texel1(b2), texel1(b3)),
    ]
}

/// One quad's X taps and weight for a row-hoisted packed POT batch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_rows_x_taps<const XR: bool>(
    u: Lane4,
    x_hi: v128,
    x_size: Lane4,
) -> Option<(Tap4, Tap4, Weight4)> {
    if XR {
        let x = u.mul_sub(x_size, Lane4::splat_f32(0.5));
        let flx = x.floor();
        if !flx.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let (x0, x1) = pot_axis_plain::<true>(flx, x_hi);
        Some((x0, x1, fixed_weights4(x.sub(flx))))
    } else {
        let (x0, x1, fx) = pot_clamp_axis(u, x_hi, x_size);
        Some((x0, x1, fixed_weights4(fx)))
    }
}

/// Fixed-point hardware-TMU bilerp and RGBA8 pack for one POT quad, matching
/// `bilerp_rgba8_quad_v` + `pack_bilerp_quad_i32` bit for bit while interleaving the
/// rounded vertical pairs directly into pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn bilerp_pack_quad_pot(
    c00: v128,
    c10: v128,
    c01: v128,
    c11: v128,
    wx1: Weight4,
    wy1: Weight4,
    alpha_mask: v128,
) -> v128 {
    let wdup = v128_or(wx1, i32x4_shl(wx1, 16));
    let wx01 = i32x4_shuffle::<0, 0, 1, 1>(wdup, wdup);
    let top01 = i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(c00), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(c10), u16x8_extend_low_u8x16(c00)),
            wx01,
        ),
    );
    let bot01 = i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(c01), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(c11), u16x8_extend_low_u8x16(c01)),
            wx01,
        ),
    );
    let wx23 = i32x4_shuffle::<2, 2, 3, 3>(wdup, wdup);
    let top23 = i16x8_add(
        i16x8_shl(u16x8_extend_high_u8x16(c00), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_high_u8x16(c10), u16x8_extend_high_u8x16(c00)),
            wx23,
        ),
    );
    let bot23 = i16x8_add(
        i16x8_shl(u16x8_extend_high_u8x16(c01), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_high_u8x16(c11), u16x8_extend_high_u8x16(c01)),
            wx23,
        ),
    );
    let lo_mask = i32x4_splat(0xffff);
    let w01 = i32x4_shuffle::<0, 0, 1, 1>(wy1, wy1);
    let w23 = i32x4_shuffle::<2, 2, 3, 3>(wy1, wy1);
    let blend = |top: v128, bot: v128, w: v128| {
        i32x4_add(i32x4_shl(top, 8), i32x4_mul(i32x4_sub(bot, top), w))
    };
    let r01_lo = blend(v128_and(top01, lo_mask), v128_and(bot01, lo_mask), w01);
    let r01_hi = blend(u32x4_shr(top01, 16), u32x4_shr(bot01, 16), w01);
    let r23_lo = blend(v128_and(top23, lo_mask), v128_and(bot23, lo_mask), w23);
    let r23_hi = blend(u32x4_shr(top23, 16), u32x4_shr(bot23, 16), w23);
    // The fixed-point channels are in `0..=255 * 65536`, so the float pack's
    // `(i * INV_255_65536 * 255 + 0.5) as u8` lands in `0.5..=255.5` and needs no clamp.
    let inv = Lane4::splat_f32(INV_255_65536);
    let max = Lane4::splat_f32(255.0);
    let half = Lane4::splat_f32(0.5);
    let round = |i: v128| {
        let normalized = Lane4(f32x4_convert_i32x4(i)).mul(inv);
        crate::math::trunc_i32_bounded_v128(normalized.mul_add(max, half).0)
    };
    let rr01_lo = round(r01_lo);
    let rr01_hi = round(r01_hi);
    let rr23_lo = round(r23_lo);
    let rr23_hi = round(r23_hi);
    let mixed01 = v128_or(rr01_lo, i32x4_shl(rr01_hi, 8));
    let mixed23 = v128_or(rr23_lo, i32x4_shl(rr23_hi, 8));
    let rg = i32x4_shuffle::<0, 2, 4, 6>(mixed01, mixed23);
    let ba = i32x4_shuffle::<1, 3, 5, 7>(mixed01, mixed23);
    v128_or(v128_or(rg, i32x4_shl(ba, 16)), alpha_mask)
}

/// Vertically blends one column's top and bottom texel pairs into `u16` RGBA lanes.
/// `t0`/`t1` hold the row-0/row-1 texel bytes for the top row then the bottom row, and
/// `wydup` holds the top weight four times followed by the bottom weight four times.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_vertical_col(t0: v128, t1: v128, wydup: v128) -> v128 {
    i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(t0), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(t1), u16x8_extend_low_u8x16(t0)),
            wydup,
        ),
    )
}

/// Channel-major fixed-point lanes of one uniform-X quad from cached vertical columns.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pot_uniform_channels(col_a: v128, col_b: v128, wx: v128) -> [v128; 4] {
    let lo_mask = i32x4_splat(0xffff);
    let a_lo = v128_and(col_a, lo_mask);
    let b_lo = v128_and(col_b, lo_mask);
    let a_hi = u32x4_shr(col_a, 16);
    let b_hi = u32x4_shr(col_b, 16);
    let blend = |a: v128, b: v128| i32x4_add(i32x4_shl(a, 8), i32x4_mul(i32x4_sub(b, a), wx));
    [
        blend(
            i32x4_shuffle::<0, 0, 2, 2>(a_lo, a_lo),
            i32x4_shuffle::<0, 0, 2, 2>(b_lo, b_lo),
        ),
        blend(
            i32x4_shuffle::<0, 0, 2, 2>(a_hi, a_hi),
            i32x4_shuffle::<0, 0, 2, 2>(b_hi, b_hi),
        ),
        blend(
            i32x4_shuffle::<1, 1, 3, 3>(a_lo, a_lo),
            i32x4_shuffle::<1, 1, 3, 3>(b_lo, b_lo),
        ),
        blend(
            i32x4_shuffle::<1, 1, 3, 3>(a_hi, a_hi),
            i32x4_shuffle::<1, 1, 3, 3>(b_hi, b_hi),
        ),
    ]
}

/// Rounds channel-major uniform-X lanes to RGBA8 and packs them like the generic pack.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_uniform_channels_pot(ch: [v128; 4], alpha_mask: v128) -> v128 {
    let inv = Lane4::splat_f32(INV_255_65536);
    let max = Lane4::splat_f32(255.0);
    let half = Lane4::splat_f32(0.5);
    let round = |i: v128| {
        let normalized = Lane4(f32x4_convert_i32x4(i)).mul(inv);
        crate::math::trunc_i32_bounded_v128(normalized.mul_add(max, half).0)
    };
    let (r, g, b, a) = (round(ch[0]), round(ch[1]), round(ch[2]), round(ch[3]));
    let rg = v128_or(r, i32x4_shl(g, 8));
    let ba = v128_or(i32x4_shl(b, 16), i32x4_shl(a, 24));
    v128_or(v128_or(rg, ba), alpha_mask)
}

/// Uniform-X packed quad from cached vertical columns, matching `bilerp_pack_quad_pot`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_uniform_cols_pack_pot(col_a: v128, col_b: v128, wx: v128, alpha_mask: v128) -> v128 {
    pack_uniform_channels_pot(pot_uniform_channels(col_a, col_b, wx), alpha_mask)
}

/// Writes one packed RGBA8 quad into `out[q * 4..q * 4 + 4]`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn write_packed_pot_quad(out: &mut [[u8; 4]; 16], q: usize, px: v128) {
    let base = (q & 3) * 4;
    out[base] = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
    out[base + 1] = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
    out[base + 2] = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
    out[base + 3] = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
}

/// Vertically blended columns of one uniform-X quad over two scalar rows.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn pot_cols_same_rows(
    r0_row: &[[u8; 4]],
    r1_row: &[[u8; 4]],
    xa: usize,
    xb: usize,
    wy: v128,
) -> (v128, v128) {
    let (m0, m1) = (r0_row.len() - 1, r1_row.len() - 1);
    let texel0 = |index: usize| u32::from_le_bytes(r0_row[index & m0]) as i32;
    let texel1 = |index: usize| u32::from_le_bytes(r1_row[index & m1]) as i32;
    let wydup = v128_or(wy, i32x4_shl(wy, 16));
    (
        pot_vertical_col(i32x4_splat(texel0(xa)), i32x4_splat(texel1(xa)), wydup),
        pot_vertical_col(i32x4_splat(texel0(xb)), i32x4_splat(texel1(xb)), wydup),
    )
}

/// Vertically blended columns of one uniform-X quad over paired top/bottom rows.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn pot_cols_paired_rows(
    pix: &[[u8; 4]],
    row0: v128,
    row1: v128,
    xa: usize,
    xb: usize,
    wy: v128,
) -> (v128, v128) {
    let mask = pix.len() - 1;
    let (r0t, r0b) = (tap_lane::<0>(row0), tap_lane::<2>(row0));
    let (r1t, r1b) = (tap_lane::<0>(row1), tap_lane::<2>(row1));
    let texel = |index: usize| u32::from_le_bytes(pix[index & mask]) as i32;
    let wydup = v128_or(wy, i32x4_shl(wy, 16));
    (
        pot_vertical_col(
            i32x4(texel(r0t | xa), texel(r0b | xa), 0, 0),
            i32x4(texel(r1t | xa), texel(r1b | xa), 0, 0),
            wydup,
        ),
        pot_vertical_col(
            i32x4(texel(r0t | xb), texel(r0b | xb), 0, 0),
            i32x4(texel(r1t | xb), texel(r1b | xb), 0, 0),
            wydup,
        ),
    )
}

/// Horizontal blend and RGBA8 pack of one quad from pre-split channel columns.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn pack_pot_uniform_cols_quad(
    r_base: v128,
    r_delta: v128,
    g_base: v128,
    g_delta: v128,
    b_base: v128,
    b_delta: v128,
    a_base: v128,
    a_delta: v128,
    wx: v128,
    alpha_mask: v128,
    inv: Lane4,
    max: Lane4,
    half: Lane4,
) -> v128 {
    let round = |i: v128| {
        let normalized = Lane4(f32x4_convert_i32x4(i)).mul(inv);
        crate::math::trunc_i32_bounded_v128(normalized.mul_add(max, half).0)
    };
    let mut px = round(i32x4_add(r_base, i32x4_mul(r_delta, wx)));
    px = i32x4_add(
        px,
        i32x4_shl(round(i32x4_add(g_base, i32x4_mul(g_delta, wx))), 8),
    );
    px = i32x4_add(
        px,
        i32x4_shl(round(i32x4_add(b_base, i32x4_mul(b_delta, wx))), 16),
    );
    px = i32x4_add(
        px,
        i32x4_shl(round(i32x4_add(a_base, i32x4_mul(a_delta, wx))), 24),
    );
    v128_or(px, alpha_mask)
}

/// Blends a run of quads that share one floored X texel column pair.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn pack_pot_cell_group<const XR: bool, const ROWS_SAME: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &[Lane4; 4],
    fl: Lane4,
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    let half = Lane4::splat_f32(0.5);
    let x_hi = i32x4_splat(x_bound);
    let (x0, x1) = if XR {
        pot_axis_plain::<true>(fl, x_hi)
    } else {
        pot_clamp_taps(fl, x_hi, x_size)
    };
    let xa = tap_lane::<0>(x0);
    let xb = tap_lane::<0>(x1);
    let wydup = v128_or(wy, i32x4_shl(wy, 16));
    let (col_a, col_b) = if ROWS_SAME {
        let w = x_bound as usize + 1;
        if w == 0 {
            return false;
        }
        let r0 = tap_lane::<0>(row0);
        let r1 = tap_lane::<0>(row1);
        let Some(r0_row) = pix.get(r0..r0 + w) else {
            return false;
        };
        let Some(r1_row) = pix.get(r1..r1 + w) else {
            return false;
        };
        if r0_row.len() != w || r1_row.len() != w || r0_row.is_empty() || r1_row.is_empty() {
            return false;
        }
        let (m0, m1) = (r0_row.len() - 1, r1_row.len() - 1);
        let texel0 = |index: usize| u32::from_le_bytes(r0_row[index & m0]) as i32;
        let texel1 = |index: usize| u32::from_le_bytes(r1_row[index & m1]) as i32;
        (
            pot_vertical_col(i32x4_splat(texel0(xa)), i32x4_splat(texel1(xa)), wydup),
            pot_vertical_col(i32x4_splat(texel0(xb)), i32x4_splat(texel1(xb)), wydup),
        )
    } else {
        let mask = pix.len() - 1;
        let (r0t, r0b) = (tap_lane::<0>(row0), tap_lane::<2>(row0));
        let (r1t, r1b) = (tap_lane::<0>(row1), tap_lane::<2>(row1));
        let texel = |index: usize| u32::from_le_bytes(pix[index & mask]) as i32;
        (
            pot_vertical_col(
                i32x4(texel(r0t | xa), texel(r0b | xa), 0, 0),
                i32x4(texel(r1t | xa), texel(r1b | xa), 0, 0),
                wydup,
            ),
            pot_vertical_col(
                i32x4(texel(r0t | xb), texel(r0b | xb), 0, 0),
                i32x4(texel(r1t | xb), texel(r1b | xb), 0, 0),
                wydup,
            ),
        )
    };
    let lo_mask = i32x4_splat(0xffff);
    let a_lo = v128_and(col_a, lo_mask);
    let b_lo = v128_and(col_b, lo_mask);
    let a_hi = u32x4_shr(col_a, 16);
    let b_hi = u32x4_shr(col_b, 16);
    let r_a = i32x4_shuffle::<0, 0, 2, 2>(a_lo, a_lo);
    let r_b = i32x4_shuffle::<0, 0, 2, 2>(b_lo, b_lo);
    let g_a = i32x4_shuffle::<0, 0, 2, 2>(a_hi, a_hi);
    let g_b = i32x4_shuffle::<0, 0, 2, 2>(b_hi, b_hi);
    let b_a = i32x4_shuffle::<1, 1, 3, 3>(a_lo, a_lo);
    let b_b = i32x4_shuffle::<1, 1, 3, 3>(b_lo, b_lo);
    let a_a = i32x4_shuffle::<1, 1, 3, 3>(a_hi, a_hi);
    let a_b = i32x4_shuffle::<1, 1, 3, 3>(b_hi, b_hi);
    let r_base = i32x4_shl(r_a, 8);
    let r_delta = i32x4_sub(r_b, r_a);
    let g_base = i32x4_shl(g_a, 8);
    let g_delta = i32x4_sub(g_b, g_a);
    let b_base = i32x4_shl(b_a, 8);
    let b_delta = i32x4_sub(b_b, b_a);
    let a_base = i32x4_shl(a_a, 8);
    let a_delta = i32x4_sub(a_b, a_a);
    let inv = Lane4::splat_f32(INV_255_65536);
    let max = Lane4::splat_f32(255.0);
    let blend = |wx: v128| {
        pack_pot_uniform_cols_quad(
            r_base, r_delta, g_base, g_delta, b_base, b_delta, a_base, a_delta, wx, alpha_mask,
            inv, max, half,
        )
    };
    for (uq, chunk) in u.iter().zip(out.chunks_exact_mut(4)) {
        let x = uq.mul_sub(x_size, half);
        let wx = fixed_weights4(x.sub(fl));
        let px = blend(wx);
        let [p0, p1, p2, p3] = chunk else {
            return false;
        };
        *p0 = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        *p1 = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        *p2 = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        *p3 = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
    }
    true
}

/// Blends four quads in one or two contiguous texel-column cells.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn pack_pot_uniform_cells_4quads<const XR: bool, const ROWS_SAME: bool>(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &[Lane4; 4],
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    let half = Lane4::splat_f32(0.5);
    let fl0 = u[0].mul_sub(x_size, half).floor();
    let fl1 = u[1].mul_sub(x_size, half).floor();
    let fl2 = u[2].mul_sub(x_size, half).floor();
    let fl3 = u[3].mul_sub(x_size, half).floor();
    if XR {
        let max_abs = i32x4_max(
            i32x4_max(fl0.abs().0, fl1.abs().0),
            i32x4_max(fl2.abs().0, fl3.abs().0),
        );
        if !Lane4(max_abs).lt(Lane4::splat_f32(1e9)).mask_all() {
            return false;
        }
    }
    let zero = i32x4_splat(0);
    let lane_uniform = |f: Lane4| v128_xor(f.0, i32x4_shuffle::<0, 0, 0, 0>(f.0, f.0));
    let diff = v128_or(
        v128_or(lane_uniform(fl0), lane_uniform(fl1)),
        v128_or(lane_uniform(fl2), lane_uniform(fl3)),
    );
    if !Lane4(i32x4_eq(diff, zero)).mask_all() {
        return false;
    }
    let eq = |a: Lane4, b: Lane4| Lane4(i32x4_eq(a.0, b.0)).mask_all();
    let eq1 = eq(fl1, fl0);
    let eq2 = eq(fl2, fl0);
    let eq3 = eq(fl3, fl0);
    if eq1 && eq2 && eq3 {
        return pack_pot_cell_group::<XR, ROWS_SAME>(
            pix, x_bound, x_size, u, fl0, row0, row1, wy, alpha_mask, out,
        );
    }
    pack_pot_uniform_cells_split(
        pix, x_bound, x_size, u, fl0, fl1, fl2, fl3, row0, row1, wy, alpha_mask, out, XR, ROWS_SAME,
    )
}

/// Boundary batches whose four quads span two X texel cells.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn pack_pot_uniform_cells_split(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &[Lane4; 4],
    fl0: Lane4,
    fl1: Lane4,
    fl2: Lane4,
    fl3: Lane4,
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
    xr: bool,
    rows_same: bool,
) -> bool {
    let eq = |a: Lane4, b: Lane4| Lane4(i32x4_eq(a.0, b.0)).mask_all();
    let (split, second) = if eq(fl1, fl0) && eq(fl2, fl0) {
        (3usize, fl3)
    } else if eq(fl1, fl0) && eq(fl2, fl3) {
        (2, fl2)
    } else if eq(fl1, fl2) && eq(fl1, fl3) {
        (1, fl1)
    } else {
        return false;
    };
    // Pad each cell group to four quads and keep only its own output rows.
    let (u_a, u_b, keep_a, keep_b) = match split {
        1 => ([u[0], u[0], u[0], u[0]], [u[1], u[2], u[3], u[3]], 4, 12),
        2 => ([u[0], u[1], u[0], u[1]], [u[2], u[3], u[2], u[3]], 8, 8),
        _ => ([u[0], u[1], u[2], u[2]], [u[3], u[3], u[3], u[3]], 12, 4),
    };
    let mut scratch_a = [[0u8; 4]; 16];
    if !pack_pot_cell_group_dyn(
        pix,
        x_bound,
        x_size,
        &u_a,
        fl0,
        row0,
        row1,
        wy,
        alpha_mask,
        &mut scratch_a,
        xr,
        rows_same,
    ) {
        return false;
    }
    out[..keep_a].copy_from_slice(&scratch_a[..keep_a]);
    let mut scratch_b = [[0u8; 4]; 16];
    if !pack_pot_cell_group_dyn(
        pix,
        x_bound,
        x_size,
        &u_b,
        second,
        row0,
        row1,
        wy,
        alpha_mask,
        &mut scratch_b,
        xr,
        rows_same,
    ) {
        return false;
    }
    out[keep_a..].copy_from_slice(&scratch_b[..keep_b]);
    true
}

/// Runtime-specialized cell group call for the rare split boundary batches.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn pack_pot_cell_group_dyn(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &[Lane4; 4],
    fl: Lane4,
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
    xr: bool,
    rows_same: bool,
) -> bool {
    match (xr, rows_same) {
        (true, true) => pack_pot_cell_group::<true, true>(
            pix, x_bound, x_size, u, fl, row0, row1, wy, alpha_mask, out,
        ),
        (true, false) => pack_pot_cell_group::<true, false>(
            pix, x_bound, x_size, u, fl, row0, row1, wy, alpha_mask, out,
        ),
        (false, true) => pack_pot_cell_group::<false, true>(
            pix, x_bound, x_size, u, fl, row0, row1, wy, alpha_mask, out,
        ),
        (false, false) => pack_pot_cell_group::<false, false>(
            pix, x_bound, x_size, u, fl, row0, row1, wy, alpha_mask, out,
        ),
    }
}

/// Row-hoisted packed POT batch: constant V across the strip resolves the V taps, row
/// bases and vertical weights once, leaving each quad only its X taps and gathers.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_packed_pot_4quads_rows<
    const XR: bool,
    const YR: bool,
    const ROWS_SAME: bool,
>(
    pix: &[[u8; 4]],
    x_bound: i32,
    x_size: Lane4,
    u: &Lane16,
    row0: v128,
    row1: v128,
    wy: v128,
    alpha_mask: v128,
    out: &mut [[u8; 4]; 16],
) -> bool {
    if pix.is_empty() {
        return false;
    }
    let x_hi = i32x4_splat(x_bound);
    let wy_paired = Lane4(i32x4_eq(wy, i32x4_shuffle::<1, 0, 3, 2>(wy, wy))).mask_all();
    if wy_paired
        && pack_pot_uniform_cells_4quads::<XR, ROWS_SAME>(
            pix, x_bound, x_size, &u.0, row0, row1, wy, alpha_mask, out,
        )
    {
        return true;
    }
    if ROWS_SAME {
        let w = x_bound as usize + 1;
        if w == 0 {
            return false;
        }
        let r0 = tap_lane::<0>(row0);
        let r1 = tap_lane::<0>(row1);
        let Some(r0_row) = pix.get(r0..r0 + w) else {
            return false;
        };
        let Some(r1_row) = pix.get(r1..r1 + w) else {
            return false;
        };
        if r0_row.len() != w || r1_row.len() != w || r0_row.is_empty() || r1_row.is_empty() {
            return false;
        }
        let mut cached_xa = usize::MAX;
        let mut cached_xb = usize::MAX;
        let mut col_a = i32x4_splat(0);
        let mut col_b = i32x4_splat(0);
        for q in 0..4 {
            let Some((x0, x1, wx)) = pot_rows_x_taps::<XR>(u.0[q], x_hi, x_size) else {
                return false;
            };
            if wy_paired && x_taps_uniform(x0, x1) {
                let xa = tap_lane::<0>(x0);
                let xb = tap_lane::<0>(x1);
                if xa != cached_xa || xb != cached_xb {
                    (col_a, col_b) = pot_cols_same_rows(r0_row, r1_row, xa, xb, wy);
                    cached_xa = xa;
                    cached_xb = xb;
                }
                let px = blend_uniform_cols_pack_pot(col_a, col_b, wx, alpha_mask);
                write_packed_pot_quad(out, q, px);
                continue;
            }
            let c = masked_taps_rows_same_v(r0_row, r1_row, x0, x1);
            let px = bilerp_pack_quad_pot(c[0], c[1], c[2], c[3], wx, wy, alpha_mask);
            write_packed_pot_quad(out, q, px);
        }
        return true;
    }
    let mask = pix.len() - 1;
    let mut cached_xa = usize::MAX;
    let mut cached_xb = usize::MAX;
    let mut col_a = i32x4_splat(0);
    let mut col_b = i32x4_splat(0);
    for q in 0..4 {
        let Some((x0, x1, wx)) = pot_rows_x_taps::<XR>(u.0[q], x_hi, x_size) else {
            return false;
        };
        if wy_paired && x_taps_uniform(x0, x1) {
            let xa = tap_lane::<0>(x0);
            let xb = tap_lane::<0>(x1);
            if xa != cached_xa || xb != cached_xb {
                (col_a, col_b) = pot_cols_paired_rows(pix, row0, row1, xa, xb, wy);
                cached_xa = xa;
                cached_xb = xb;
            }
            let px = blend_uniform_cols_pack_pot(col_a, col_b, wx, alpha_mask);
            write_packed_pot_quad(out, q, px);
            continue;
        }
        let (p00, p10, p01, p11) = masked_taps_rows::<ROWS_SAME>(pix, mask, row0, row1, x0, x1);
        let px = bilerp_pack_quad_pot(
            u32x4(p00[0], p00[1], p00[2], p00[3]),
            u32x4(p10[0], p10[1], p10[2], p10[3]),
            u32x4(p01[0], p01[1], p01[2], p01[3]),
            u32x4(p11[0], p11[1], p11[2], p11[3]),
            wx,
            wy,
            alpha_mask,
        );
        write_packed_pot_quad(out, q, px);
    }
    true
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
    if qm == 0xF && v_rows_uniform(v) {
        let Some((row0, row1, wy)) = pot_v_rows::<YR>(v, y_bound, w_shift, y_size) else {
            return false;
        };
        if rows_uniform(row0, row1) {
            return sample_u8_packed_pot_4quads_rows::<XR, YR, true>(
                pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, out,
            );
        }
        return sample_u8_packed_pot_4quads_rows::<XR, YR, false>(
            pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, out,
        );
    }
    sample_u8_packed_pot_4quads_generic::<XR, YR>(
        pix, x_bound, y_bound, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
    )
}

/// Generic POT packed batch, kept out of line so the constant-V dispatcher stays spill-free.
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
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let (Some((xr, xb)), Some((yr, yb))) = (plain_pot_rule(self.ws), plain_pot_rule(self.wt))
        {
            let x_size = Lane4::splat_f32((xb + 1) as f32);
            let y_size = Lane4::splat_f32((yb + 1) as f32);
            let w_shift = self.w.trailing_zeros();
            let done = match (xr, yr) {
                (true, true) => sample_u8_linear_pot_4quads_plain::<true, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (true, false) => sample_u8_linear_pot_4quads_plain::<true, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (false, true) => sample_u8_linear_pot_4quads_plain::<false, true>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
                (false, false) => sample_u8_linear_pot_4quads_plain::<false, false>(
                    self.pixels,
                    xb,
                    yb,
                    w_shift,
                    x_size,
                    y_size,
                    u,
                    v,
                    qm,
                    out,
                ),
            };
            if done {
                return;
            }
        }
        sample_u8_linear_pot_4quads_mirror(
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
            match (xr, yr) {
                (true, true) => sample_u8_packed_pot_4quads_plain::<true, true>(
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
                ),
                (true, false) => sample_u8_packed_pot_4quads_plain::<true, false>(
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
                ),
                (false, true) => sample_u8_packed_pot_4quads_plain::<false, true>(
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
                ),
                (false, false) => sample_u8_packed_pot_4quads_plain::<false, false>(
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
                ),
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
    /// precomputing X taps once per span and writing directly into `dst` (RGBA8, `dst_stride` px).
    #[allow(clippy::too_many_arguments)]
    pub fn blit_axis_aligned_rgba8_rows(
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
            match (xr, yr) {
                (true, true) => blit_axis_aligned_pot_impl::<true, true>(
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
                ),
                (true, false) => blit_axis_aligned_pot_impl::<true, false>(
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
                ),
                (false, true) => blit_axis_aligned_pot_impl::<false, true>(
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
                ),
                (false, false) => blit_axis_aligned_pot_impl::<false, false>(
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
                ),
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
    let tex_w = x_bound as usize + 1;
    let span_w = (x1 - x0) as usize;
    let chunks4 = span_w / 4;
    let x_hi = i32x4_splat(x_bound);
    let y_hi = i32x4_splat(y_bound);
    let mut xab_table = Vec::with_capacity(chunks4);
    let mut wx_table = Vec::with_capacity(chunks4);
    let mut mixed_x01 = Vec::new();
    let offsets = Lane4::from_f32s(0.5, 1.5, 2.5, 3.5);
    for c in 0..chunks4 {
        let xs = Lane4::splat_f32((x0 + (c as i32) * 4) as f32).add(offsets);
        let u = gux.mul_add(xs, guc);
        let Some((tx0, tx1, wx)) = pot_rows_x_taps::<XR>(u, x_hi, x_size) else {
            return false;
        };
        if x_taps_uniform(tx0, tx1) && tex_w <= 32768 {
            let xa = tap_lane::<0>(tx0) as u32;
            let xb = tap_lane::<0>(tx1) as u32;
            xab_table.push(xa | (xb << 15));
        } else {
            let idx = mixed_x01.len() as u32;
            mixed_x01.push((tx0, tx1));
            xab_table.push(0x8000_0000 | idx);
        }
        wx_table.push(wx);
    }
    let row_bytes = dst_stride * 4;
    let x_byte = (x0 as usize) * 4;
    let span_bytes = span_w * 4;
    let tex_mask = tex_w - 1;
    let mut prev_key = u64::MAX;
    let mut prev_off = 0usize;
    for y in y0..y1 {
        let v = gvy.mul_add(Lane4::splat_f32(y as f32 + 0.5), gvc);
        let Some((ty0, ty1, wy)) = pot_rows_x_taps::<YR>(v, y_hi, y_size) else {
            return false;
        };
        let sy0 = tap_lane::<0>(ty0);
        let sy1 = tap_lane::<0>(ty1);
        let wy_s = i32x4_extract_lane::<0>(wy) as u32;
        let row_key = (sy0 as u64) | ((sy1 as u64) << 20) | ((wy_s as u64) << 40);
        let dst_off = (y as usize) * row_bytes + x_byte;
        if dst_off + span_bytes > dst.len() {
            return false;
        }
        if row_key == prev_key {
            dst.copy_within(prev_off..prev_off + span_bytes, dst_off);
            continue;
        }
        let r0 = sy0 << w_shift;
        let r1 = sy1 << w_shift;
        let (Some(r0_row), Some(r1_row)) = (pix.get(r0..r0 + tex_w), pix.get(r1..r1 + tex_w))
        else {
            return false;
        };
        let wydup = v128_or(wy, i32x4_shl(wy, 16));
        let dst_row = &mut dst[dst_off..dst_off + span_bytes];
        let (dst_chunks, _) = dst_row.as_chunks_mut::<16>();
        let mut cached_xab = u32::MAX;
        let mut col_a = i32x4_splat(0);
        let mut col_b = i32x4_splat(0);
        for ((dst_slot, &xab), &wx) in dst_chunks
            .iter_mut()
            .zip(xab_table.iter())
            .zip(wx_table.iter())
        {
            let px = if (xab & 0x8000_0000) == 0 {
                if xab != cached_xab {
                    let xa = (xab & 0x7FFF) as usize & tex_mask;
                    let xb = ((xab >> 15) & 0x7FFF) as usize & tex_mask;
                    let t0a = u32::from_le_bytes(r0_row[xa]) as i32;
                    let t1a = u32::from_le_bytes(r1_row[xa]) as i32;
                    let t0b = u32::from_le_bytes(r0_row[xb]) as i32;
                    let t1b = u32::from_le_bytes(r1_row[xb]) as i32;
                    col_a = pot_vertical_col(i32x4_splat(t0a), i32x4_splat(t1a), wydup);
                    col_b = pot_vertical_col(i32x4_splat(t0b), i32x4_splat(t1b), wydup);
                    cached_xab = xab;
                }
                blend_uniform_cols_pack_pot(col_a, col_b, wx, alpha_mask)
            } else {
                let (tx0, tx1) = mixed_x01[(xab & 0x7FFF_FFFF) as usize];
                let c = masked_taps_rows_same_v(r0_row, r1_row, tx0, tx1);
                bilerp_pack_quad_pot(c[0], c[1], c[2], c[3], wx, wy, alpha_mask)
            };
            let lo = core::arch::wasm32::u64x2_extract_lane::<0>(px).to_le_bytes();
            let hi = core::arch::wasm32::u64x2_extract_lane::<1>(px).to_le_bytes();
            dst_slot[0..8].copy_from_slice(&lo);
            dst_slot[8..16].copy_from_slice(&hi);
        }
        prev_key = row_key;
        prev_off = dst_off;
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

    #[allow(clippy::too_many_arguments)]
    fn rows_reference<const XR: bool, const YR: bool, const ROWS_SAME: bool>(
        pix: &[[u8; 4]],
        x_bound: i32,
        x_size: Lane4,
        u: &Lane16,
        row0: v128,
        row1: v128,
        wy: v128,
        alpha_mask: v128,
        out: &mut [[u8; 4]; 16],
    ) -> bool {
        if pix.is_empty() {
            return false;
        }
        let x_hi = i32x4_splat(x_bound);
        if ROWS_SAME {
            let w = x_bound as usize + 1;
            if w == 0 {
                return false;
            }
            let (r0, r1) = (tap_lane::<0>(row0), tap_lane::<0>(row1));
            let Some(r0_row) = pix.get(r0..r0 + w) else {
                return false;
            };
            let Some(r1_row) = pix.get(r1..r1 + w) else {
                return false;
            };
            if r0_row.len() != w || r1_row.len() != w || r0_row.is_empty() || r1_row.is_empty() {
                return false;
            }
            for q in 0..4 {
                let Some((x0, x1, wx)) = pot_rows_x_taps::<XR>(u.0[q], x_hi, x_size) else {
                    return false;
                };
                let c = masked_taps_rows_same_v(r0_row, r1_row, x0, x1);
                let px = bilerp_pack_quad_pot(c[0], c[1], c[2], c[3], wx, wy, alpha_mask);
                write_packed_pot_quad(out, q, px);
            }
            return true;
        }
        let mask = pix.len() - 1;
        for q in 0..4 {
            let Some((x0, x1, wx)) = pot_rows_x_taps::<XR>(u.0[q], x_hi, x_size) else {
                return false;
            };
            let (p00, p10, p01, p11) = masked_taps_rows::<ROWS_SAME>(pix, mask, row0, row1, x0, x1);
            let px = bilerp_pack_quad_pot(
                u32x4(p00[0], p00[1], p00[2], p00[3]),
                u32x4(p10[0], p10[1], p10[2], p10[3]),
                u32x4(p01[0], p01[1], p01[2], p01[3]),
                u32x4(p11[0], p11[1], p11[2], p11[3]),
                wx,
                wy,
                alpha_mask,
            );
            write_packed_pot_quad(out, q, px);
        }
        true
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

    fn check_rows<const XR: bool, const YR: bool, const ROWS_SAME: bool>(
        pix: &[[u8; 4]],
        w: usize,
        h: usize,
        u: &Lane16,
        v: &Lane16,
        wy_override: Option<v128>,
    ) {
        check_rows_alpha::<XR, YR, ROWS_SAME>(
            pix,
            w,
            h,
            u,
            v,
            wy_override,
            i32x4_shl(i32x4_splat(0xFF), 24),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn check_rows_alpha<const XR: bool, const YR: bool, const ROWS_SAME: bool>(
        pix: &[[u8; 4]],
        w: usize,
        h: usize,
        u: &Lane16,
        v: &Lane16,
        wy_override: Option<v128>,
        alpha_mask: v128,
    ) {
        let (x_bound, y_bound) = (w as i32 - 1, h as i32 - 1);
        let (x_size, y_size) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
        let w_shift = w.trailing_zeros();
        let Some((row0, row1, wy)) = pot_v_rows::<YR>(v, y_bound, w_shift, y_size) else {
            panic!("pot_v_rows failed");
        };
        assert_eq!(
            rows_uniform(row0, row1),
            ROWS_SAME,
            "rows_uniform mismatch XR={XR} YR={YR}"
        );
        let wy = wy_override.unwrap_or(wy);
        let mut got = [[0u8; 4]; 16];
        let mut want = [[0u8; 4]; 16];
        let ok = sample_u8_packed_pot_4quads_rows::<XR, YR, ROWS_SAME>(
            pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, &mut got,
        );
        let ref_ok = rows_reference::<XR, YR, ROWS_SAME>(
            pix, x_bound, x_size, u, row0, row1, wy, alpha_mask, &mut want,
        );
        assert_eq!(ok, ref_ok, "contract XR={XR} YR={YR} ROWS_SAME={ROWS_SAME}");
        assert!(ok, "rows rejected XR={XR} YR={YR} ROWS_SAME={ROWS_SAME}");
        assert_eq!(
            got, want,
            "rows parity XR={XR} YR={YR} ROWS_SAME={ROWS_SAME}"
        );
        if wy_override.is_none() && v_rows_uniform(v) {
            let mut generic = [[0u8; 4]; 16];
            let generic_ok = sample_u8_packed_pot_4quads_generic::<XR, YR>(
                pix,
                x_bound,
                y_bound,
                w_shift,
                x_size,
                y_size,
                u,
                v,
                0xF,
                alpha_mask,
                &mut generic,
            );
            assert_eq!(generic_ok, ok, "generic contract XR={XR} YR={YR}");
            assert_eq!(
                got, generic,
                "generic parity XR={XR} YR={YR} ROWS_SAME={ROWS_SAME}"
            );
        }
    }

    fn check_all_combos(
        pix: &[[u8; 4]],
        w: usize,
        h: usize,
        u: &Lane16,
        v_same: &Lane16,
        v_split: &Lane16,
    ) {
        check_rows::<false, false, true>(pix, w, h, u, v_same, None);
        check_rows::<false, true, true>(pix, w, h, u, v_same, None);
        check_rows::<true, false, true>(pix, w, h, u, v_same, None);
        check_rows::<true, true, true>(pix, w, h, u, v_same, None);
        check_rows::<false, false, false>(pix, w, h, u, v_split, None);
        check_rows::<false, true, false>(pix, w, h, u, v_split, None);
        check_rows::<true, false, false>(pix, w, h, u, v_split, None);
        check_rows::<true, true, false>(pix, w, h, u, v_split, None);
    }

    /// Magnified 15x strips hit the uniform-X cache; edges and straddles fall back bit exactly.
    #[test]
    fn packed_pot_rows_matches_reference_across_x_patterns() {
        let (w, h) = (16usize, 16usize);
        let pix = test_pixels(w, h);
        let step = 1.0 / 15.0;
        let v_same = uniform_v((2.2 + 0.5) / h as f32, (2.2 + step + 0.5) / h as f32);
        let v_split = uniform_v((2.2 + 0.5) / h as f32, (4.7 + 0.5) / h as f32);
        let patterns = [
            u_quads(
                w,
                [
                    [2.2, 2.2 + step, 2.2, 2.2 + step],
                    [
                        2.2 + 2.0 * step,
                        2.2 + 3.0 * step,
                        2.2 + 2.0 * step,
                        2.2 + 3.0 * step,
                    ],
                    [
                        2.2 + 4.0 * step,
                        2.2 + 5.0 * step,
                        2.2 + 4.0 * step,
                        2.2 + 5.0 * step,
                    ],
                    [
                        2.2 + 6.0 * step,
                        2.2 + 7.0 * step,
                        2.2 + 6.0 * step,
                        2.2 + 7.0 * step,
                    ],
                ],
            ),
            u_quads(
                w,
                [
                    [2.9, 2.9 + step, 2.9, 2.9 + step],
                    [3.1, 3.1 + step, 3.1, 3.1 + step],
                    [3.3, 3.3 + step, 3.3, 3.3 + step],
                    [3.5, 3.5 + step, 3.5, 3.5 + step],
                ],
            ),
            u_quads(
                w,
                [
                    [14.2, 14.3, 14.2, 14.3],
                    [15.2, 15.3, 15.2, 15.3],
                    [14.8, 15.4, 14.8, 15.4],
                    [15.5, 15.8, 15.5, 15.8],
                ],
            ),
            u_quads(
                w,
                [
                    [2.9, 3.1, 2.9, 3.1],
                    [3.9, 4.2, 3.9, 4.2],
                    [2.8, 2.9, 2.8, 2.9],
                    [5.9, 6.4, 5.9, 6.4],
                ],
            ),
            u_quads(
                w,
                [
                    [2.2, 2.3, 3.4, 3.5],
                    [4.1, 4.2, 5.3, 5.4],
                    [2.2, 4.3, 2.4, 4.5],
                    [1.1, 1.2, 1.3, 1.4],
                ],
            ),
            u_quads(
                w,
                [
                    [-1.2, -0.4, -1.2, -0.4],
                    [14.2, 15.4, 14.2, 15.4],
                    [15.1, 15.9, 15.1, 15.9],
                    [0.2, 0.3, 0.4, 0.5],
                ],
            ),
        ];
        for u in &patterns {
            check_all_combos(&pix, w, h, u, &v_same, &v_split);
        }
        // Unpaired vertical weights keep the original per-lane path and stay bit exact.
        let unpaired_wy = i32x4(100, 101, 200, 201);
        check_rows::<false, false, true>(&pix, w, h, &patterns[0], &v_same, Some(unpaired_wy));
        check_rows::<false, false, false>(&pix, w, h, &patterns[0], &v_split, Some(unpaired_wy));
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

    fn check_linear_rows<const XR: bool, const YR: bool>(
        pix: &[[u8; 4]],
        w: usize,
        h: usize,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
    ) {
        let (x_bound, y_bound) = (w as i32 - 1, h as i32 - 1);
        let (x_size, y_size) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
        let w_shift = w.trailing_zeros();
        let zeroish = x_size.mul(Lane4::splat_f32(0.0));
        let x_hi = i32x4_splat(x_bound);
        let y_hi = i32x4_splat(y_bound);
        let row_scale = i32x4_splat(1 << w_shift);
        let limit = zeroish.add(Lane4::splat_f32(1e9));
        let neg_half = zeroish.sub(Lane4::splat_f32(0.5));
        let weight_scale = zeroish.add(Lane4::splat_f32(256.0));
        let weight_half = zeroish.add(Lane4::splat_f32(0.5));
        let mut got = [Lane16::zero(); 4];
        let mut want = [Lane16::zero(); 4];
        let rows_ok = sample_u8_linear_pot_rows_scaled::<XR, YR>(
            pix,
            x_hi,
            y_hi,
            row_scale,
            limit,
            neg_half,
            weight_scale,
            weight_half,
            x_size,
            y_size,
            u,
            v,
            qm,
            &mut got,
        );
        let plain_ok = sample_u8_linear_pot_4quads_plain_scaled::<XR, YR>(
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
            &mut want,
        );
        assert_eq!(
            rows_ok, plain_ok,
            "rows contract XR={XR} YR={YR} qm={qm:#x}"
        );
        if !rows_ok {
            return;
        }
        for c in 0..4 {
            for q in 0..4 {
                assert_eq!(
                    got[c].0[q].to_bits(),
                    want[c].0[q].to_bits(),
                    "rows bits XR={XR} YR={YR} qm={qm:#x} c={c} q={q}"
                );
            }
        }
    }

    /// Constant-V linear rows match the per-quad linear kernel bit for bit.
    #[test]
    fn linear_rows_scaled_matches_plain_scaled() {
        let (w, h) = (16usize, 16usize);
        let pix = test_pixels(w, h);
        let step = 1.0 / 15.0;
        let u = u_quads(
            w,
            [
                [2.2, 2.2 + step, 2.2, 2.2 + step],
                [2.9, 2.9 + step, 2.9, 2.9 + step],
                [3.1, 3.1 + step, 3.1, 3.1 + step],
                [15.2, 15.2 + step, 15.2, 15.2 + step],
            ],
        );
        let vs = [
            uniform_v((2.2 + 0.5) / h as f32, (2.2 + step + 0.5) / h as f32),
            uniform_v((2.2 + 0.5) / h as f32, (4.7 + 0.5) / h as f32),
        ];
        for v in &vs {
            for qm in [0xFu8, 0b0101, 0b1010, 0x0] {
                check_linear_rows::<false, false>(&pix, w, h, &u, v, qm);
                check_linear_rows::<false, true>(&pix, w, h, &u, v, qm);
                check_linear_rows::<true, false>(&pix, w, h, &u, v, qm);
                check_linear_rows::<true, true>(&pix, w, h, &u, v, qm);
            }
        }
        // Out-of-range X and V both decline with the same contract.
        let huge_u = Lane16([Lane4::splat_f32(1e30); 4]);
        check_linear_rows::<false, false>(&pix, w, h, &huge_u, &vs[0], 0xF);
        check_linear_rows::<true, false>(&pix, w, h, &huge_u, &vs[0], 0xF);
        let huge_v = Lane16([Lane4::splat_f32(1e30); 4]);
        check_linear_rows::<false, false>(&pix, w, h, &u, &huge_v, 0xF);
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

    /// 15x-magnified 128x128 strips hit same-cell and straddling batches for every mode.
    #[test]
    fn packed_pot_rows_1080p_strips_match_reference() {
        let (w, h) = (128usize, 128usize);
        let pix = test_pixels(w, h);
        let strips = [0usize, 8, 16, 24, 48, 80, 1912];
        let row_pairs = [(0usize, 1usize, true), (3, 4, false)];
        let alpha_masks = [i32x4_splat(0), i32x4_shl(i32x4_splat(0xFF), 24)];
        for &qx in &strips {
            let u = strip_u_1080p(qx);
            for &(y0, y1, same) in &row_pairs {
                let v = uniform_v((y0 as f32 + 0.5) / 1080.0, (y1 as f32 + 0.5) / 1080.0);
                for &alpha_mask in &alpha_masks {
                    if same {
                        check_rows_alpha::<false, false, true>(
                            &pix, w, h, &u, &v, None, alpha_mask,
                        );
                        check_rows_alpha::<false, true, true>(&pix, w, h, &u, &v, None, alpha_mask);
                        check_rows_alpha::<true, false, true>(&pix, w, h, &u, &v, None, alpha_mask);
                        check_rows_alpha::<true, true, true>(&pix, w, h, &u, &v, None, alpha_mask);
                    } else {
                        check_rows_alpha::<false, false, false>(
                            &pix, w, h, &u, &v, None, alpha_mask,
                        );
                        check_rows_alpha::<false, true, false>(
                            &pix, w, h, &u, &v, None, alpha_mask,
                        );
                        check_rows_alpha::<true, false, false>(
                            &pix, w, h, &u, &v, None, alpha_mask,
                        );
                        check_rows_alpha::<true, true, false>(&pix, w, h, &u, &v, None, alpha_mask);
                    }
                }
            }
        }
    }

    /// Out-of-range UVs keep the rows kernel bit-exact with the reference contract.
    #[test]
    fn packed_pot_rows_oob_uvs_match_reference() {
        let (w, h) = (128usize, 128usize);
        let pix = test_pixels(w, h);
        let u = u_quads(
            1920,
            [
                [-40.0, -38.5, -40.0, -38.5],
                [1900.5, 1902.0, 1900.5, 1902.0],
                [10.0, 10.5, 10.0, 10.5],
                [2000.0, 2001.5, 2000.0, 2001.5],
            ],
        );
        let v_pairs = [
            (uniform_v(0.5 / 128.0, 1.0 / 128.0), true),
            (uniform_v(0.5 / 128.0, 1.5 / 128.0), false),
            (uniform_v(-3.0 / 128.0, -2.6 / 128.0), true),
            (uniform_v(-3.0 / 128.0, 130.5 / 128.0), false),
        ];
        let alpha_mask = i32x4_shl(i32x4_splat(0xFF), 24);
        for &(v, same) in &v_pairs {
            if same {
                check_rows_alpha::<false, false, true>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<false, true, true>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<true, false, true>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<true, true, true>(&pix, w, h, &u, &v, None, alpha_mask);
            } else {
                check_rows_alpha::<false, false, false>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<false, true, false>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<true, false, false>(&pix, w, h, &u, &v, None, alpha_mask);
                check_rows_alpha::<true, true, false>(&pix, w, h, &u, &v, None, alpha_mask);
            }
        }
        let huge = Lane16([Lane4::splat_f32(1e30); 4]);
        let (x_bound, y_bound) = (w as i32 - 1, h as i32 - 1);
        let (x_size, y_size) = (Lane4::splat_f32(128.0), Lane4::splat_f32(128.0));
        let v_same = uniform_v(0.5 / 128.0, 1.0 / 128.0);
        let (row0, row1, wy) = pot_v_rows::<true>(&v_same, y_bound, 7, y_size).unwrap();
        let mut got = [[0u8; 4]; 16];
        let mut want = [[0u8; 4]; 16];
        let ok = sample_u8_packed_pot_4quads_rows::<true, true, true>(
            &pix, x_bound, x_size, &huge, row0, row1, wy, alpha_mask, &mut got,
        );
        let ref_ok = rows_reference::<true, true, true>(
            &pix, x_bound, x_size, &huge, row0, row1, wy, alpha_mask, &mut want,
        );
        assert_eq!(ok, ref_ok, "huge repeat contract");
        assert!(!ok, "huge repeat must decline");
        let (row0, row1, wy) = pot_v_rows::<false>(&v_same, y_bound, 7, y_size).unwrap();
        let ok = sample_u8_packed_pot_4quads_rows::<false, false, true>(
            &pix, x_bound, x_size, &huge, row0, row1, wy, alpha_mask, &mut got,
        );
        let ref_ok = rows_reference::<false, false, true>(
            &pix, x_bound, x_size, &huge, row0, row1, wy, alpha_mask, &mut want,
        );
        assert_eq!(ok, ref_ok, "huge clamp contract");
        assert!(ok, "huge clamp handled");
        assert_eq!(got, want, "huge clamp parity");
    }

    /// The uniform-cell helper handles one or two cells and declines mixed quads.
    #[test]
    fn packed_pot_uniform_cells_handles_splits_and_rejects_mixed() {
        let (w, h) = (128usize, 128usize);
        let pix = test_pixels(w, h);
        let x_size = Lane4::splat_f32(128.0);
        let y_size = Lane4::splat_f32(128.0);
        let alpha_mask = i32x4_shl(i32x4_splat(0xFF), 24);
        let v = uniform_v(0.5 / 128.0, 1.0 / 128.0);
        let (row0, row1, wy) = pot_v_rows::<false>(&v, 127, 7, y_size).unwrap();
        let mut fast = [[0u8; 4]; 16];
        let mut rows = [[0u8; 4]; 16];
        let u_same = strip_u_1080p(8);
        assert!(pack_pot_uniform_cells_4quads::<false, true>(
            &pix, 127, x_size, &u_same.0, row0, row1, wy, alpha_mask, &mut fast,
        ));
        assert!(sample_u8_packed_pot_4quads_rows::<false, false, true>(
            &pix, 127, x_size, &u_same, row0, row1, wy, alpha_mask, &mut rows,
        ));
        assert_eq!(fast, rows, "same-cell fast path parity");
        for &qx in &[16usize, 48, 80] {
            let u_split = strip_u_1080p(qx);
            let mut fast_split = [[0u8; 4]; 16];
            let mut rows_split = [[0u8; 4]; 16];
            assert!(pack_pot_uniform_cells_4quads::<false, true>(
                &pix,
                127,
                x_size,
                &u_split.0,
                row0,
                row1,
                wy,
                alpha_mask,
                &mut fast_split,
            ));
            assert!(sample_u8_packed_pot_4quads_rows::<false, false, true>(
                &pix,
                127,
                x_size,
                &u_split,
                row0,
                row1,
                wy,
                alpha_mask,
                &mut rows_split,
            ));
            assert_eq!(fast_split, rows_split, "two-cell split parity qx={qx}");
        }
        let mut out = [[0u8; 4]; 16];
        let u_edge = strip_u_1080p(0);
        assert!(
            !pack_pot_uniform_cells_4quads::<false, true>(
                &pix, 127, x_size, &u_edge.0, row0, row1, wy, alpha_mask, &mut out,
            ),
            "in-quad boundary must decline"
        );
        let u_noncontig = u_quads(
            1920,
            [
                [8.0, 9.0, 8.0, 9.0],
                [22.0, 23.0, 22.0, 23.0],
                [10.0, 11.0, 10.0, 11.0],
                [24.0, 25.0, 24.0, 25.0],
            ],
        );
        assert!(
            !pack_pot_uniform_cells_4quads::<false, true>(
                &pix,
                127,
                x_size,
                &u_noncontig.0,
                row0,
                row1,
                wy,
                alpha_mask,
                &mut out,
            ),
            "non-contiguous cells must decline"
        );
        let huge = Lane16([Lane4::splat_f32(1e30); 4]);
        assert!(
            !pack_pot_uniform_cells_4quads::<true, true>(
                &pix, 127, x_size, &huge.0, row0, row1, wy, alpha_mask, &mut out,
            ),
            "huge repeat UVs must decline"
        );
        let mut fast_clamp = [[0u8; 4]; 16];
        let mut rows_clamp = [[0u8; 4]; 16];
        assert!(pack_pot_uniform_cells_4quads::<false, true>(
            &pix,
            127,
            x_size,
            &huge.0,
            row0,
            row1,
            wy,
            alpha_mask,
            &mut fast_clamp,
        ));
        assert!(sample_u8_packed_pot_4quads_rows::<false, false, true>(
            &pix,
            127,
            x_size,
            &huge,
            row0,
            row1,
            wy,
            alpha_mask,
            &mut rows_clamp,
        ));
        assert_eq!(fast_clamp, rows_clamp, "huge clamp fast path parity");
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
