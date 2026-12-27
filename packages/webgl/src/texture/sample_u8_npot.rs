// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Hot linear U8 path for any axis size: row-major taps, no modulo, no traps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    let taps = npot_quad_taps(ws, wt, u, v);
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pixels.get(..count).filter(|_| count != 0)) else {
        return sample_u8_general(
            pixels,
            w,
            ws,
            wt,
            u.to_f32s(),
            v.to_f32s(),
            w as u32,
            height,
        );
    };
    blend_quad_npot(pix, w, x, y)
}

/// `sample_u8_linear_npot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let count = w.saturating_mul(height as usize);
    let taps = npot_quad_taps(ws, wt, u, v);
    // `get` keeps a short buffer on the zero-filling path instead of a slice panic.
    let (Some((x, y)), Some(pix)) = (taps, pixels.get(..count).filter(|_| count != 0)) else {
        let color = sample_u8_linear_npot_quad(pixels, w, height, u, v, ws, wt);
        out[0].0[q] = color[0];
        out[1].0[q] = color[1];
        out[2].0[q] = color[2];
        out[3].0[q] = color[3];
        return;
    };
    blend_quad_npot_into(out, q, pix, w, x, y);
}

/// Nearest taps for one `CLAMP_TO_EDGE` axis with the bound splats hoisted out of the loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn clamp_nearest_taps_splat(c: Lane4, size_f: Lane4, max_f: Lane4, zero: Lane4) -> Tap4 {
    let x = c.mul(size_f);
    let clamped = max_f.min(zero.max(x));
    crate::math::trunc_i32_bounded_v128(clamped.0)
}

/// Four RGBA8 texel words to channel-major float quads scaled by `scale`, using the
/// caller's byte-mask splat so it is not rematerialized per quad.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn rgba8_words_to_f32_mask(words: [u32; 4], mask: v128, scale: Lane4) -> [Lane4; 4] {
    let w = u32x4(words[0], words[1], words[2], words[3]);
    let r = v128_and(w, mask);
    let g = v128_and(u32x4_shr(w, 8), mask);
    let b = v128_and(u32x4_shr(w, 16), mask);
    let a = u32x4_shr(w, 24);
    [
        Lane4(f32x4_mul(f32x4_convert_i32x4(r), scale.0)),
        Lane4(f32x4_mul(f32x4_convert_i32x4(g), scale.0)),
        Lane4(f32x4_mul(f32x4_convert_i32x4(b), scale.0)),
        Lane4(f32x4_mul(f32x4_convert_i32x4(a), scale.0)),
    ]
}

/// Four RGBA8 texel words to channel-major float quads scaled by `scale`, without transposes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn rgba8_words_to_f32(words: [u32; 4], scale: Lane4) -> [Lane4; 4] {
    rgba8_words_to_f32_mask(words, i32x4_splat(0xff), scale)
}

/// Writes one POT nearest quad, masking the index vector into the POT slice.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_pot_nearest_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    idx: v128,
    mask: usize,
    byte_mask: v128,
    scale: Lane4,
) {
    let offsets = tap_array(idx).map(|i| i & mask);
    let words = [
        u32::from_le_bytes(pix[offsets[0]]),
        u32::from_le_bytes(pix[offsets[1]]),
        u32::from_le_bytes(pix[offsets[2]]),
        u32::from_le_bytes(pix[offsets[3]]),
    ];
    write_quad_into(out, q, rgba8_words_to_f32_mask(words, byte_mask, scale));
}

/// Writes one NPOT nearest quad, clamping the extracted index lanes to `last`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_npot_nearest_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    idx: v128,
    last: usize,
    byte_mask: v128,
    scale: Lane4,
) {
    let offsets = tap_array(idx);
    let words = [
        u32::from_le_bytes(pix[offsets[0].min(last)]),
        u32::from_le_bytes(pix[offsets[1].min(last)]),
        u32::from_le_bytes(pix[offsets[2].min(last)]),
        u32::from_le_bytes(pix[offsets[3].min(last)]),
    ];
    write_quad_into(out, q, rgba8_words_to_f32_mask(words, byte_mask, scale));
}

/// Writes one NPOT nearest quad from pre-sliced top and bottom rows, clamping X lanes.
/// `x_lim` is already bounded by the row length, so every gather is provably in bounds.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_npot_nearest_row_quad(
    out: &mut [Lane16; 4],
    q: usize,
    top_row: &[[u8; 4]],
    bot_row: &[[u8; 4]],
    xs: Tap4,
    x_lim: usize,
    byte_mask: v128,
    scale: Lane4,
) {
    let x0 = tap_lane::<0>(xs).min(x_lim);
    let x1 = tap_lane::<1>(xs).min(x_lim);
    let x2 = tap_lane::<2>(xs).min(x_lim);
    let x3 = tap_lane::<3>(xs).min(x_lim);
    let words = [
        u32::from_le_bytes(top_row[x0]),
        u32::from_le_bytes(top_row[x1]),
        u32::from_le_bytes(bot_row[x2]),
        u32::from_le_bytes(bot_row[x3]),
    ];
    write_quad_into(out, q, rgba8_words_to_f32_mask(words, byte_mask, scale));
}

/// Non-mirror axis kinds for the const-specialized NPOT linear batch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_KIND_POT_REPEAT: u8 = 0;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_KIND_CLAMP: u8 = 1;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_KIND_REPEAT: u8 = 2;

/// Axis kind and bound of a non-mirror NPOT wrap; `None` for mirrored repeat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn plain_npot_rule(wrap: AxisWrap) -> Option<(u8, i32)> {
    match wrap {
        AxisWrap::PotRepeat(mask) => Some((NPOT_KIND_POT_REPEAT, mask)),
        AxisWrap::Clamp(max) => Some((NPOT_KIND_CLAMP, max)),
        AxisWrap::NpotRepeat(size) => Some((NPOT_KIND_REPEAT, size)),
        AxisWrap::Mirror(_) => None,
    }
}

/// Axis size in texels for a plain NPOT rule kind and bound.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn npot_axis_size(kind: u8, bound: i32) -> u32 {
    if kind == NPOT_KIND_REPEAT {
        bound as u32
    } else {
        (bound + 1) as u32
    }
}

/// Bilinear taps for one NPOT quad: plain rules share the batch's fused tap kernel, so the
/// per-quad and 4-quad kernels stay bit-exact on wasm32.
#[inline(always)]
fn npot_quad_taps(ws: AxisWrap, wt: AxisWrap, u: Lane4, v: Lane4) -> Option<(QuadAxis, QuadAxis)> {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let plain = match (plain_npot_rule(ws), plain_npot_rule(wt)) {
        (Some((xk, xb)), Some((yk, yb))) if xk != NPOT_KIND_CLAMP || yk != NPOT_KIND_CLAMP => {
            Some((xk, xb, yk, yb))
        }
        _ => None,
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some((xk, xb, yk, yb)) = plain {
        return plain_npot_taps_pair(xk, xb, yk, yb, u, v);
    }
    match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    }
}

/// Integer taps for one NPOT-repeat axis, with `|fl| < 4n` folded without a divide.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_repeat_axis(fl: Lane4, bound: i32) -> Option<(Tap4, Tap4)> {
    // `|fl| < 4n` keeps the wrap to two additions and three subtractions: no divide.
    if !fl.abs().lt(Lane4::splat_f32((4 * bound) as f32)).mask_all() {
        return None;
    }
    let zero = i32x4_splat(0);
    let n4 = i32x4_splat(bound);
    let two_n = i32x4_splat(2 * bound);
    let mut i = crate::math::trunc_i32_bounded_v128(fl.0);
    i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
    i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
    for _ in 0..3 {
        i = lane_select_i32(i, i32x4_sub(i, n4), i32x4_lt(i, n4));
    }
    let next = i32x4_add(i, i32x4_splat(1));
    Some((i, lane_select_i32(next, zero, i32x4_lt(next, n4))))
}

/// Integer taps for one axis of a plain NPOT rule, with the kind as a value.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_axis_plain_dyn(kind: u8, fl: Lane4, bound: i32) -> Option<(Tap4, Tap4)> {
    match kind {
        NPOT_KIND_REPEAT => npot_repeat_axis(fl, bound),
        NPOT_KIND_POT_REPEAT => Some(pot_axis_plain::<true>(fl, i32x4_splat(bound))),
        _ => Some(pot_axis_plain::<false>(fl, i32x4_splat(bound))),
    }
}

/// True when every lane of both floored coordinates has `|fl| < limit`, the magnitude-bits
/// guard `sample_u8_pot::floors_in_range` uses to keep NaN and infinity above any limit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_floors_in_range(flx: Lane4, fly: Lane4, limit: Lane4) -> bool {
    let max_bits = i32x4_max(flx.abs().0, fly.abs().0);
    Lane4(max_bits).lt(limit).mask_all()
}

/// Both axes' bilinear taps for one NPOT quad, one fused `mul_sub` per axis, with the wrap
/// kinds as values.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn plain_npot_taps_pair(
    xk: u8,
    xb: i32,
    yk: u8,
    yb: i32,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    if xk == NPOT_KIND_CLAMP && yk == NPOT_KIND_CLAMP {
        return Some((clamp_linear_taps(u, xb), clamp_linear_taps(v, yb)));
    }
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(Lane4::splat_f32(npot_axis_size(xk, xb) as f32), half);
    let y = v.mul_sub(Lane4::splat_f32(npot_axis_size(yk, yb) as f32), half);
    let (flx, fly) = (x.floor(), y.floor());
    if !npot_floors_in_range(flx, fly, Lane4::splat_f32(1e9)) {
        return None;
    }
    let (x0, x1) = npot_axis_plain_dyn(xk, flx, xb)?;
    let (y0, y1) = npot_axis_plain_dyn(yk, fly, yb)?;
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Both axes' bilinear taps for one NPOT quad, with both wrap kinds fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fast_taps_npot_pair<const XK: u8, const YK: u8>(
    x_bound: i32,
    y_bound: i32,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    plain_npot_taps_pair(XK, x_bound, YK, y_bound, u, v)
}

/// Bilinear taps for one mirrored axis, with the power-of-two rule fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn mirror_axis_taps<const POT: bool>(size: i32, c: Lane4) -> Option<QuadAxis> {
    let half = Lane4::splat_f32(0.5);
    let size_f = Lane4::splat_f32(size as f32);
    if POT {
        if !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let p = c.floor();
        let f = c.sub(p);
        let bit = v128_and(crate::math::trunc_i32_bounded_v128(p.0), i32x4_splat(1));
        let odd = Lane4(i32x4_ne(bit, i32x4_splat(0)));
        let one = Lane4::splat_f32(1.0);
        let mirrored = Lane4::select(odd, one.sub(f), f);
        let x = mirrored.mul(size_f).sub(half);
        let fl = x.floor();
        if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let bound = size - 1;
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        Some((mirror_taps(i0, bound), mirror_taps(i1, bound), x.sub(fl)))
    } else {
        let x = c.mul(size_f).sub(half);
        let period = size_f.add(size_f);
        if !x.abs().le(period).mask_all() {
            return None;
        }
        let zero = Lane4::zero();
        let m = x.add(period.mask_zero(x.lt(zero)));
        let m = m.sub(period.mask_zero(m.ge(period)));
        let period_minus_one = period.sub(Lane4::splat_f32(1.0));
        let xm = Lane4::select(m.ge(size_f), period_minus_one.sub(m), m);
        let fl = xm.floor();
        let i = crate::math::trunc_i32_bounded_v128(fl.0);
        let one_i = i32x4_splat(1);
        let n_minus_one = i32x4_sub(crate::math::trunc_i32_bounded_v128(size_f.0), one_i);
        let t0 = i32x4_max(i, i32x4_splat(0));
        let t1 = i32x4_min(i32x4_add(i, one_i), n_minus_one);
        Some((t0, t1, xm.sub(fl)))
    }
}

/// Both axes' NPOT mirrored taps from runtime sizes, sharing the fold constants.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn mirror_npot_taps_pair(
    x_size: i32,
    y_size: i32,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let xs = Lane4::splat_f32(x_size as f32);
    let ys = Lane4::splat_f32(y_size as f32);
    let x = u.mul(xs).sub(half);
    let y = v.mul(ys).sub(half);
    let x_period = xs.add(xs);
    let y_period = ys.add(ys);
    if !x.abs().le(x_period).mask_all() || !y.abs().le(y_period).mask_all() {
        return None;
    }
    let zero = Lane4::zero();
    let one_f = Lane4::splat_f32(1.0);
    let x_one = x_period.sub(one_f);
    let y_one = y_period.sub(one_f);
    let xm = {
        let m = x.add(x_period.mask_zero(x.lt(zero)));
        let m = m.sub(x_period.mask_zero(m.ge(x_period)));
        Lane4::select(m.ge(xs), x_one.sub(m), m)
    };
    let ym = {
        let m = y.add(y_period.mask_zero(y.lt(zero)));
        let m = m.sub(y_period.mask_zero(m.ge(y_period)));
        Lane4::select(m.ge(ys), y_one.sub(m), m)
    };
    let (flx, fly) = (xm.floor(), ym.floor());
    let one_i = i32x4_splat(1);
    let ix = crate::math::trunc_i32_bounded_v128(flx.0);
    let iy = crate::math::trunc_i32_bounded_v128(fly.0);
    let x_last = i32x4_sub(crate::math::trunc_i32_bounded_v128(xs.0), one_i);
    let y_last = i32x4_sub(crate::math::trunc_i32_bounded_v128(ys.0), one_i);
    let zero_i = i32x4_splat(0);
    let x_t0 = i32x4_max(ix, zero_i);
    let y_t0 = i32x4_max(iy, zero_i);
    let x_t1 = i32x4_min(i32x4_add(ix, one_i), x_last);
    let y_t1 = i32x4_min(i32x4_add(iy, one_i), y_last);
    Some(((x_t0, x_t1, xm.sub(flx)), (y_t0, y_t1, ym.sub(fly))))
}

/// Four-quad NPOT linear batch for two mirrored axes; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_mirror2<const XPOT: bool, const YPOT: bool>(
    pix: &[[u8; 4]],
    x_size: i32,
    y_size: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let taps = if !XPOT && !YPOT {
            mirror_npot_taps_pair(x_size, y_size, u.0[q], v.0[q])
        } else {
            match (
                mirror_axis_taps::<XPOT>(x_size, u.0[q]),
                mirror_axis_taps::<YPOT>(y_size, v.0[q]),
            ) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            }
        };
        let Some((x, y)) = taps else {
            return false;
        };
        blend_quad_npot_into(out, q, pix, row, x, y);
    }
    true
}

/// Four-quad NPOT linear batch for non-mirrored wraps; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_plain<const XK: u8, const YK: u8>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) = fast_taps_npot_pair::<XK, YK>(x_bound, y_bound, u.0[q], v.0[q]) else {
            return false;
        };
        blend_quad_npot_into(out, q, pix, row, x, y);
    }
    true
}

/// Runtime-indexed table of the const-specialized NPOT linear arms; keeps `wasm-opt -O3`
/// from inlining all nine quad loops into the batch entry.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type NpotLinearPlainFn =
    fn(&[[u8; 4]], i32, i32, usize, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_LINEAR_PLAIN: [NpotLinearPlainFn; 9] = [
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_POT_REPEAT, NPOT_KIND_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_CLAMP, NPOT_KIND_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_POT_REPEAT>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_plain::<NPOT_KIND_REPEAT, NPOT_KIND_REPEAT>,
];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_LINEAR_MIRROR: [NpotLinearPlainFn; 4] = [
    sample_u8_linear_npot_4quads_mirror2::<true, true>,
    sample_u8_linear_npot_4quads_mirror2::<true, false>,
    sample_u8_linear_npot_4quads_mirror2::<false, true>,
    sample_u8_linear_npot_4quads_mirror2::<false, false>,
];

/// Runtime-indexed cold fallback table for the NPOT linear batch.
pub(super) type NpotLinearFallbackFn =
    fn(&[[u8; 4]], u32, u32, AxisWrap, AxisWrap, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

pub(super) const NPOT_LINEAR_FALLBACK: [NpotLinearFallbackFn; 2] = [
    sample_u8_linear_npot_4quads_short,
    sample_u8_linear_npot_4quads_mirror,
];

/// 16-wide linear U8 path for any axis size, on the same TMU kernel as the POT batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let Some(pix) = pixels.get(..count).filter(|_| count != 0) else {
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (AxisWrap::Mirror(xn), AxisWrap::Mirror(yn)) = (ws, wt) {
        let row = w as usize;
        let xp = (xn as u32).is_power_of_two();
        let yp = (yn as u32).is_power_of_two();
        let idx = usize::from(!xp) * 2 + usize::from(!yp);
        if NPOT_LINEAR_MIRROR[idx](pix, xn, yn, row, u, v, qm, out) {
            return;
        }
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some((xk, xb)), Some((yk, yb))) = (plain_npot_rule(ws), plain_npot_rule(wt)) {
        let row = w as usize;
        let idx = (xk as usize) * 3 + (yk as usize);
        let ok = NPOT_LINEAR_PLAIN[idx](pix, xb, yb, row, u, v, qm, out);
        if ok {
            return;
        }
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    sample_u8_linear_npot_4quads_mirror(pix, w, h, ws, wt, u, v, qm, out);
}

/// Cold NPOT linear batch for mirrored wraps; mirrors and huge UVs keep the exact wrap.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_mirror(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || pixels.len() < count {
        sample_u8_linear_npot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_rule(rs, u.0[q]), fast_taps_rule(rt, v.0[q])) else {
            sample_u8_linear_npot_4quads_short(pix, w, h, ws, wt, u, v, qm, out);
            return;
        };
        blend_quad_npot_into(out, q, pix, w as usize, x, y);
    }
}

/// Cold per-quad fallback for the NPOT linear batch: short buffers and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_u8_linear_npot_quad_into(pixels, w as usize, h, u.0[q], v.0[q], ws, wt, out, q);
    }
}

/// Reads one RGBA8 texel at an index clamped to the non-empty slice.
#[inline(always)]
pub(super) fn u8_lane_at(pixels: &[[u8; 4]], index: usize, last: usize) -> Lane4 {
    Lane4::from_u8x4(pixels[index.min(last)])
}

/// Runtime-indexed cold fallback table for the NPOT nearest batch.
pub(super) type NpotNearestFallbackFn =
    fn(&[[u8; 4]], u32, u32, AxisWrap, AxisWrap, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_npot_fallback_wrap(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    sample_u8_nearest_npot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
}

pub(super) const NPOT_NEAREST_FALLBACK: [NpotNearestFallbackFn; 2] = [
    sample_u8_nearest_npot_4quads_short,
    sample_u8_nearest_npot_fallback_wrap,
];

/// 16-wide nearest U8 path for any axis size: one row-major gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_npot_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let fb = usize::from(qm & 1 != 0);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if let Some(pix) = pixels.get(..count) {
            if !pix.is_empty() {
                if let (AxisWrap::Clamp(xm), AxisWrap::Clamp(ym)) = (ws, wt) {
                    if qm == 0xF
                        && v_rows_uniform(v)
                        && npot_clamp_rows_4quads(pix, w as usize, xm, ym, u, v, out)
                    {
                        return;
                    }
                }
            }
        }
        NPOT_NEAREST_OUTLINE[fb](pixels, w, h, ws, wt, u, v, qm, out);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if count == 0 || pixels.len() < count {
            NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        }
        let pix = &pixels[..count];
        let last = pix.len() - 1;
        let row = w as usize;
        let scale = Lane4::splat_f32(INV_255);
        let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
        if !plain_float_rule(rs) || !plain_float_rule(rt) {
            NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        }
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let (Some(xs), Some(ys)) = (
                plain_nearest_taps(rs, u.0[q]),
                plain_nearest_taps(rt, v.0[q]),
            ) else {
                NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
                return;
            };
            let px = [
                u8_lane_at(pix, tap_lane::<0>(ys) * row + tap_lane::<0>(xs), last),
                u8_lane_at(pix, tap_lane::<1>(ys) * row + tap_lane::<1>(xs), last),
                u8_lane_at(pix, tap_lane::<2>(ys) * row + tap_lane::<2>(xs), last),
                u8_lane_at(pix, tap_lane::<3>(ys) * row + tap_lane::<3>(xs), last),
            ];
            let quad = Lane4::transpose4(px);
            write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
        }
    }
}

/// Row `y` of a `row`-wide level, `None` when the level is too short to hold it.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_row(pix: &[[u8; 4]], y: usize, row: usize) -> Option<&[[u8; 4]]> {
    let start = y.checked_mul(row)?;
    let end = start.checked_add(row)?;
    pix.get(start..end)
}

/// Four `CLAMP_TO_EDGE` NPOT quads on one shared V row vector, straight-line for TurboFan.
/// Returns false when the level is too short for the clamped rows, so the caller falls back.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn npot_clamp_rows_4quads(
    pix: &[[u8; 4]],
    row: usize,
    xm: i32,
    ym: i32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let x_size = Lane4::splat_f32((xm + 1) as f32);
    let y_size = Lane4::splat_f32((ym + 1) as f32);
    let x_max = Lane4::splat_f32(xm as f32);
    let y_max = Lane4::splat_f32(ym as f32);
    let zero = Lane4::zero();
    let byte_mask = i32x4_splat(0xff);
    let scale = Lane4::splat_f32(INV_255);
    let ys = clamp_nearest_taps_splat(v.0[0], y_size, y_max, zero);
    // `ys` is already clamped to `ym`, so both row indices are in range.
    let y0 = tap_lane::<0>(ys);
    let y1 = tap_lane::<2>(ys);
    let (Some(top_row), Some(bot_row)) = (npot_row(pix, y0, row), npot_row(pix, y1, row)) else {
        return false;
    };
    let Some(row_last) = top_row.len().checked_sub(1) else {
        return false;
    };
    let x_lim = (xm as usize).min(row_last);
    let xs = clamp_nearest_taps_splat(u.0[0], x_size, x_max, zero);
    write_npot_nearest_row_quad(out, 0, top_row, bot_row, xs, x_lim, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[1], x_size, x_max, zero);
    write_npot_nearest_row_quad(out, 1, top_row, bot_row, xs, x_lim, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[2], x_size, x_max, zero);
    write_npot_nearest_row_quad(out, 2, top_row, bot_row, xs, x_lim, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[3], x_size, x_max, zero);
    write_npot_nearest_row_quad(out, 3, top_row, bot_row, xs, x_lim, byte_mask, scale);
    true
}

/// Non-row-uniform NPOT nearest batch, outlined so the hot `Clamp`/`Clamp` arm stays small.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_outline_impl(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let count = (w as usize).saturating_mul(h as usize);
    let fb = usize::from(qm & 1 != 0);
    if count == 0 || pixels.len() < count {
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    let last = pix.len() - 1;
    let row = w as usize;
    if let (AxisWrap::Clamp(xm), AxisWrap::Clamp(ym)) = (ws, wt) {
        let x_size = Lane4::splat_f32((xm + 1) as f32);
        let y_size = Lane4::splat_f32((ym + 1) as f32);
        let x_max = Lane4::splat_f32(xm as f32);
        let y_max = Lane4::splat_f32(ym as f32);
        let zero = Lane4::zero();
        let row_v = i32x4_splat(row as i32);
        let byte_mask = i32x4_splat(0xff);
        let scale = Lane4::splat_f32(INV_255);
        let quads = 4 + (w as usize >> 13);
        for q in 0..quads {
            let q = q & 3;
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = clamp_nearest_taps_splat(u.0[q], x_size, x_max, zero);
            let ys = clamp_nearest_taps_splat(v.0[q], y_size, y_max, zero);
            let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
            write_npot_nearest_quad(out, q, pix, idx, last, byte_mask, scale);
        }
        return;
    }
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let scale = Lane4::splat_f32(INV_255);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        };
        let px = [
            u8_lane_at(pix, tap_lane::<0>(ys) * row + tap_lane::<0>(xs), last),
            u8_lane_at(pix, tap_lane::<1>(ys) * row + tap_lane::<1>(xs), last),
            u8_lane_at(pix, tap_lane::<2>(ys) * row + tap_lane::<2>(xs), last),
            u8_lane_at(pix, tap_lane::<3>(ys) * row + tap_lane::<3>(xs), last),
        ];
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_outline0(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    sample_u8_nearest_npot_outline_impl(pixels, w, h, ws, wt, u, v, qm, out);
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_npot_outline1(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    sample_u8_nearest_npot_outline_impl(pixels, w, h, ws, wt, u, v, qm & 0x0F, out);
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_NEAREST_OUTLINE: [NpotNearestFallbackFn; 2] = [
    sample_u8_nearest_npot_outline0,
    sample_u8_nearest_npot_outline1,
];

/// Cold per-quad fallback for the NPOT nearest batch, writing each active quad whole.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_npot_4quads_short(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // The general nearest kernel keeps the exact scalar wrap for non-finite or huge UVs.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = sample_u8_nearest_quad(
            pixels,
            w as usize,
            ws,
            wt,
            u.0[q].to_f32s(),
            v.0[q].to_f32s(),
            w,
            h,
        );
        write_quad_into(out, q, color);
    }
}

/// `(y << w_shift) | x` per lane, masked into the POT slice.
#[inline(always)]
pub(super) fn nearest_offsets(xs: Tap4, ys: Tap4, w_shift: u32, mask: usize) -> [usize; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        tap_array(v128_or(i32x4_shl(ys, w_shift), xs)).map(|i| i & mask)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        core::array::from_fn(|l| ((ys[l] << w_shift) | xs[l]) & mask)
    }
}

/// Hot nearest U8 path for `Clamp`/`PotRepeat` axes: one masked gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_pot_4quads(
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
    let fb = usize::from(qm & 1 != 0);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if let Some(pix) = pixels.get(..count) {
            if !pix.is_empty() {
                if let (FastWrap::Clamp(xm), FastWrap::Clamp(ym)) = (ws, wt) {
                    if qm == 0xF {
                        let mask = pix.len() - 1;
                        pot_clamp_4quads(pix, mask, w as usize, xm, ym, u, v, out);
                        return;
                    }
                }
            }
        }
        POT_NEAREST_OUTLINE[fb](pixels, w, h, ws, wt, u, v, qm, out);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if count == 0 || pixels.len() < count {
            NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        }
        let pix = &pixels[..count];
        let mask = pix.len() - 1;
        let shift = w.trailing_zeros();
        let scale = Lane4::splat_f32(INV_255);
        let (rs, rt) = (TapRule::new(ws), TapRule::new(wt));
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let (Some(xs), Some(ys)) = (nearest_tap4_pot(rs, u.0[q]), nearest_tap4_pot(rt, v.0[q]))
            else {
                NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
                return;
            };
            let offsets = nearest_offsets(xs, ys, shift, mask);
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                px[l] = fetch_u8_lane(pix, offsets[l]);
            }
            let quad = Lane4::transpose4(px);
            write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
        }
    }
}

/// Four `CLAMP_TO_EDGE` POT quads, straight-line so TurboFan keeps the splats in XMMs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn pot_clamp_4quads(
    pix: &[[u8; 4]],
    mask: usize,
    row: usize,
    xm: i32,
    ym: i32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) {
    let x_size = Lane4::splat_f32((xm + 1) as f32);
    let y_size = Lane4::splat_f32((ym + 1) as f32);
    let x_max = Lane4::splat_f32(xm as f32);
    let y_max = Lane4::splat_f32(ym as f32);
    let zero = Lane4::zero();
    let row_v = i32x4_splat(row as i32);
    let byte_mask = i32x4_splat(0xff);
    let scale = Lane4::splat_f32(INV_255);
    let xs = clamp_nearest_taps_splat(u.0[0], x_size, x_max, zero);
    let ys = clamp_nearest_taps_splat(v.0[0], y_size, y_max, zero);
    let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
    write_pot_nearest_quad(out, 0, pix, idx, mask, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[1], x_size, x_max, zero);
    let ys = clamp_nearest_taps_splat(v.0[1], y_size, y_max, zero);
    let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
    write_pot_nearest_quad(out, 1, pix, idx, mask, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[2], x_size, x_max, zero);
    let ys = clamp_nearest_taps_splat(v.0[2], y_size, y_max, zero);
    let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
    write_pot_nearest_quad(out, 2, pix, idx, mask, byte_mask, scale);
    let xs = clamp_nearest_taps_splat(u.0[3], x_size, x_max, zero);
    let ys = clamp_nearest_taps_splat(v.0[3], y_size, y_max, zero);
    let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
    write_pot_nearest_quad(out, 3, pix, idx, mask, byte_mask, scale);
}

/// Non-hot POT nearest batch, outlined so the hot `Clamp`/`Clamp` arm stays small.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_pot_outline_impl(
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
    let fb = usize::from(qm & 1 != 0);
    if count == 0 || pixels.len() < count {
        NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    let shift = w.trailing_zeros();
    let mask = count - 1;
    if let (FastWrap::Clamp(xm), FastWrap::Clamp(ym)) = (ws, wt) {
        let x_size = Lane4::splat_f32((xm + 1) as f32);
        let y_size = Lane4::splat_f32((ym + 1) as f32);
        let x_max = Lane4::splat_f32(xm as f32);
        let y_max = Lane4::splat_f32(ym as f32);
        let zero = Lane4::zero();
        let row_v = i32x4_splat(w as i32);
        let byte_mask = i32x4_splat(0xff);
        let scale = Lane4::splat_f32(INV_255);
        let quads = 4 + (w as usize >> 13);
        for q in 0..quads {
            let q = q & 3;
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = clamp_nearest_taps_splat(u.0[q], x_size, x_max, zero);
            let ys = clamp_nearest_taps_splat(v.0[q], y_size, y_max, zero);
            let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
            write_pot_nearest_quad(out, q, pix, idx, mask, byte_mask, scale);
        }
        return;
    }
    if let (FastWrap::PotRepeat(xm), FastWrap::PotRepeat(ym)) = (ws, wt) {
        let x_size = Lane4::splat_f32((xm + 1) as f32);
        let y_size = Lane4::splat_f32((ym + 1) as f32);
        let xm_v = i32x4_splat(xm);
        let ym_v = i32x4_splat(ym);
        let limit = Lane4::splat_f32(1e9);
        let byte_mask = i32x4_splat(0xff);
        let scale = Lane4::splat_f32(INV_255);
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let x = u.0[q].mul(x_size).floor();
            let y = v.0[q].mul(y_size).floor();
            if !x.abs().lt(limit).and(y.abs().lt(limit)).mask_all() {
                NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
                return;
            }
            let xs = v128_and(crate::math::trunc_i32_bounded_v128(x.0), xm_v);
            let ys = v128_and(crate::math::trunc_i32_bounded_v128(y.0), ym_v);
            let idx = v128_or(i32x4_shl(ys, shift), xs);
            write_pot_nearest_quad(out, q, pix, idx, mask, byte_mask, scale);
        }
        return;
    }
    let x_size = Lane4::splat_f32(ws.size() as f32);
    let y_size = Lane4::splat_f32(wt.size() as f32);
    let limit = Lane4::splat_f32(1e9);
    let byte_mask = i32x4_splat(0xff);
    let scale = Lane4::splat_f32(INV_255);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let x = u.0[q].mul(x_size).floor();
        let y = v.0[q].mul(y_size).floor();
        if !x.abs().lt(limit).and(y.abs().lt(limit)).mask_all() {
            NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
            return;
        }
        let xs = nearest_axis_fast(ws, x);
        let ys = nearest_axis_fast(wt, y);
        let offsets = nearest_offsets(xs, ys, shift, mask);
        let words = [
            u32::from_le_bytes(pix[offsets[0]]),
            u32::from_le_bytes(pix[offsets[1]]),
            u32::from_le_bytes(pix[offsets[2]]),
            u32::from_le_bytes(pix[offsets[3]]),
        ];
        write_quad_into(out, q, rgba8_words_to_f32_mask(words, byte_mask, scale));
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_pot_outline0(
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
    sample_u8_nearest_pot_outline_impl(pixels, w, h, ws, wt, u, v, qm, out);
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn sample_u8_nearest_pot_outline1(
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
    sample_u8_nearest_pot_outline_impl(pixels, w, h, ws, wt, u, v, qm & 0x0F, out);
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const POT_NEAREST_OUTLINE: [NpotPotFallbackFn; 2] = [
    sample_u8_nearest_pot_outline0,
    sample_u8_nearest_pot_outline1,
];

/// Runtime-indexed cold fallback table for the nearest POT batch.
pub(super) type NpotPotFallbackFn =
    fn(&[[u8; 4]], u32, u32, FastWrap, FastWrap, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_pot_fallback_wrap(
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
    sample_u8_nearest_pot_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
}

pub(super) const NPOT_POT_FALLBACK: [NpotPotFallbackFn; 2] = [
    sample_u8_nearest_pot_4quads_short,
    sample_u8_nearest_pot_fallback_wrap,
];

/// Cold per-quad fallback for the nearest POT batch, writing each active quad whole.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_pot_4quads_short(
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
    // The general nearest kernel keeps the exact scalar wrap for non-finite or huge UVs.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = sample_u8_nearest_quad(
            pixels,
            w as usize,
            ws.axis(),
            wt.axis(),
            u.0[q].to_f32s(),
            v.0[q].to_f32s(),
            w,
            h,
        );
        write_quad_into(out, q, color);
    }
}

/// Cold per-quad fallback that writes the color into `out` instead of returning an array.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_quad_lane_into(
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
    let color = sample_u8_linear_pot_quad(pixels, w, height, u, v, ws, wt);
    out[0].0[q] = color[0];
    out[1].0[q] = color[1];
    out[2].0[q] = color[2];
    out[3].0[q] = color[3];
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_pot_4quads_short(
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
    // The per-quad kernel picks the fixed-point blend or the exact scalar wrap itself, so a
    // quad with a non-finite UV cannot drag the rest of the batch onto a different formula.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_u8_linear_pot_quad_lane_into(pixels, w as usize, h, u.0[q], v.0[q], ws, wt, out, q);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(w: usize, h: usize) -> Vec<[u8; 4]> {
        let mut pix = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                pix.push([
                    (x * 37 + y * 11 + 1) as u8,
                    (y * 53 + x * 7 + 3) as u8,
                    (x * y + 5) as u8,
                    (255u8).wrapping_sub((x * 3 + y * 5) as u8),
                ]);
            }
        }
        pix
    }

    fn edge_u() -> Lane16 {
        let coords = [
            -2.5f32,
            -1.0,
            -1e-7,
            -0.0,
            0.0,
            1e-7,
            0.25,
            0.5,
            0.999,
            1.0,
            1.001,
            1.25,
            2.0,
            3.5,
            f32::NAN,
            f32::INFINITY,
        ];
        Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]))
    }

    fn uniform_v(top: f32, bot: f32) -> Lane16 {
        Lane16([Lane4::from_f32s(top, top, bot, bot); 4])
    }

    fn split_v() -> Lane16 {
        let coords = [
            -1.5f32,
            -0.25,
            -0.0,
            0.2,
            0.5,
            0.75,
            1.0,
            1.5,
            f32::NAN,
            f32::NEG_INFINITY,
            f32::INFINITY,
            1e30,
            0.125,
            0.375,
            0.625,
            0.875,
        ];
        Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]))
    }

    fn assert_quads_eq(got: &[Lane16; 4], want: &[Lane16; 4], case: &str) {
        for c in 0..4 {
            for q in 0..4 {
                assert_eq!(
                    got[c].0[q].to_bits(),
                    want[c].0[q].to_bits(),
                    "{case} channel {c} quad {q}"
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_quad(
        pixels: &[[u8; 4]],
        w: u32,
        h: u32,
        ws: AxisWrap,
        wt: AxisWrap,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let color = sample_u8_nearest_quad(
                pixels,
                w as usize,
                ws,
                wt,
                u.0[q].to_f32s(),
                v.0[q].to_f32s(),
                w,
                h,
            );
            write_quad_into(out, q, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_pot_batch(
        pixels: &[[u8; 4]],
        w: u32,
        h: u32,
        wrap_s: WrapMode,
        wrap_t: WrapMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        case: &str,
    ) {
        let ws = FastWrap::new(axis_wrap(w, wrap_s)).expect("POT fast wrap");
        let wt = FastWrap::new(axis_wrap(h, wrap_t)).expect("POT fast wrap");
        let mut got = [Lane16::splat_f32(9.0); 4];
        let mut want = [Lane16::splat_f32(9.0); 4];
        sample_u8_nearest_pot_4quads(pixels, w, h, ws, wt, u, v, qm, &mut got);
        reference_quad(
            pixels,
            w,
            h,
            axis_wrap(w, wrap_s),
            axis_wrap(h, wrap_t),
            u,
            v,
            qm,
            &mut want,
        );
        assert_quads_eq(&got, &want, case);
    }

    #[allow(clippy::too_many_arguments)]
    fn check_npot_batch(
        pixels: &[[u8; 4]],
        w: u32,
        h: u32,
        wrap_s: WrapMode,
        wrap_t: WrapMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        case: &str,
    ) {
        let ws = axis_wrap(w, wrap_s);
        let wt = axis_wrap(h, wrap_t);
        let mut got = [Lane16::splat_f32(9.0); 4];
        let mut want = [Lane16::splat_f32(9.0); 4];
        sample_u8_nearest_npot_4quads(pixels, w, h, ws, wt, u, v, qm, &mut got);
        reference_quad(pixels, w, h, ws, wt, u, v, qm, &mut want);
        assert_quads_eq(&got, &want, case);
    }

    const WRAPS: [WrapMode; 3] = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    const QMS: [u8; 6] = [0xF, 0b0101, 0b1010, 0b0001, 0b1000, 0];

    #[test]
    fn nearest_pot_batch_matches_scalar_across_wraps_and_dims() {
        let u = edge_u();
        let v_uniform = uniform_v(0.25, 0.75);
        let v_oob = uniform_v(f32::NAN, f32::INFINITY);
        let v_split = split_v();
        for &(w, h) in &[(1u32, 1u32), (4, 4), (8, 2), (256, 256)] {
            let pix = pixels(w as usize, h as usize);
            for ws in WRAPS {
                for wt in WRAPS {
                    for &qm in &QMS {
                        for (tag, v) in [
                            ("uniform", &v_uniform),
                            ("oob", &v_oob),
                            ("split", &v_split),
                        ] {
                            check_pot_batch(
                                &pix,
                                w,
                                h,
                                ws,
                                wt,
                                &u,
                                v,
                                qm,
                                &format!("POT {w}x{h} {ws:?}/{wt:?} qm={qm:#x} {tag}"),
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nearest_npot_batch_matches_scalar_across_wraps_and_dims() {
        let u = edge_u();
        let v_uniform = uniform_v(0.25, 0.75);
        let v_oob = uniform_v(f32::NAN, f32::INFINITY);
        let v_split = split_v();
        for &(w, h) in &[(13u32, 7u32), (800, 600), (8, 13), (1, 1)] {
            let pix = pixels(w as usize, h as usize);
            for ws in WRAPS {
                for wt in WRAPS {
                    for &qm in &QMS {
                        for (tag, v) in [
                            ("uniform", &v_uniform),
                            ("oob", &v_oob),
                            ("split", &v_split),
                        ] {
                            // Skip repeated split-v checks on the large 800x600 table.
                            if w == 800 && tag == "split" && qm != 0xF && qm != 0b0101 {
                                continue;
                            }
                            check_npot_batch(
                                &pix,
                                w,
                                h,
                                ws,
                                wt,
                                &u,
                                v,
                                qm,
                                &format!("NPOT {w}x{h} {ws:?}/{wt:?} qm={qm:#x} {tag}"),
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn nearest_npot_repeat_and_clamp_disagree_outside_unit_range() {
        let pix = pixels(13, 7);
        let u = Lane16::splat_f32(1.25);
        let v = uniform_v(0.5, 0.5);
        let mut repeat = [Lane16::zero(); 4];
        let mut clamp = [Lane16::zero(); 4];
        let ws_repeat = axis_wrap(13, WrapMode::Repeat);
        let ws_clamp = axis_wrap(13, WrapMode::ClampToEdge);
        let wt = axis_wrap(7, WrapMode::ClampToEdge);
        sample_u8_nearest_npot_4quads(&pix, 13, 7, ws_repeat, wt, &u, &v, 0xF, &mut repeat);
        sample_u8_nearest_npot_4quads(&pix, 13, 7, ws_clamp, wt, &u, &v, 0xF, &mut clamp);
        assert_ne!(
            repeat[0].0[0].to_bits(),
            clamp[0].0[0].to_bits(),
            "NPOT repeat and clamp must select different texels"
        );
    }

    /// Per-quad reference for the NPOT linear batch.
    #[allow(clippy::too_many_arguments)]
    fn linear_reference_quads(
        pixels: &[[u8; 4]],
        w: u32,
        h: u32,
        ws: AxisWrap,
        wt: AxisWrap,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let color = sample_u8_linear_npot_quad(pixels, w as usize, h, u.0[q], v.0[q], ws, wt);
            for c in 0..4 {
                out[c].0[q] = color[c];
            }
        }
    }

    fn finite_lanes(coords: &[f32; 16]) -> Lane16 {
        Lane16::from_array(core::array::from_fn(|i| {
            let c = coords[i];
            if c.is_finite() {
                c
            } else {
                0.25
            }
        }))
    }

    /// NPOT linear batches stay bit-exact with the per-quad kernel on edge coordinates,
    /// 1x1/odd/large dimensions and every wrap pair, and reject non-finite UVs cleanly.
    #[test]
    fn linear_npot_batch_matches_quads_on_edges_dims_and_nonfinite_uvs() {
        let edge = [
            -2.5f32, -1.0, -1e-7, -0.0, 0.0, 1e-7, 0.25, 0.5, 0.999, 1.0, 1.001, 1.25, 2.0, 3.5,
            0.125, 0.875,
        ];
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1.0,
            f32::NAN,
            f32::NEG_INFINITY,
            1e30,
            0.5,
            f32::INFINITY,
            0.25,
            -1e30,
            0.75,
            f32::NAN,
            2.0,
            f32::INFINITY,
            0.125,
        ];
        let u_fin = finite_lanes(&edge);
        let v_fin = finite_lanes(&core::array::from_fn(|i| edge[(i * 5 + 3) % 16]));
        let u_bad = Lane16::from_array(bad);
        let v_bad = Lane16::from_array(core::array::from_fn(|i| bad[(i * 7 + 1) % 16]));
        for &(w, h) in &[(1u32, 1u32), (3, 5), (7, 3), (13, 7), (64, 32), (1023, 513)] {
            let pix = pixels(w as usize, h as usize);
            for ws_mode in WRAPS {
                for wt_mode in WRAPS {
                    let ws = axis_wrap(w, ws_mode);
                    let wt = axis_wrap(h, wt_mode);
                    for &qm in &[0xF, 0x5] {
                        let mut got = [Lane16::splat_f32(9.0); 4];
                        let mut want = [Lane16::splat_f32(9.0); 4];
                        sample_u8_linear_npot_4quads(
                            &pix, w, h, ws, wt, &u_fin, &v_fin, qm, &mut got,
                        );
                        linear_reference_quads(&pix, w, h, ws, wt, &u_fin, &v_fin, qm, &mut want);
                        assert_quads_eq(
                            &got,
                            &want,
                            &format!("linear {w}x{h} {ws_mode:?}/{wt_mode:?} qm={qm:#x}"),
                        );
                        let mut got_bad = [Lane16::splat_f32(9.0); 4];
                        let mut want_bad = [Lane16::splat_f32(9.0); 4];
                        sample_u8_linear_npot_4quads(
                            &pix,
                            w,
                            h,
                            ws,
                            wt,
                            &u_bad,
                            &v_bad,
                            qm,
                            &mut got_bad,
                        );
                        linear_reference_quads(
                            &pix,
                            w,
                            h,
                            ws,
                            wt,
                            &u_bad,
                            &v_bad,
                            qm,
                            &mut want_bad,
                        );
                        let both_clamp =
                            matches!(ws, AxisWrap::Clamp(_)) && matches!(wt, AxisWrap::Clamp(_));
                        if both_clamp {
                            // Clamp accepts non-finite coordinates on the fixed-point path;
                            // check it stays a normalized value or NaN instead of matching
                            // the scalar wrap fallback.
                            for (c, channel) in got_bad.iter().enumerate() {
                                for (q, quad) in channel.0.iter().enumerate() {
                                    if qm & (1 << q) == 0 {
                                        continue;
                                    }
                                    let val = quad.to_f32s()[0];
                                    assert!(
                                        val.is_nan() || (0.0..=1.0).contains(&val),
                                        "clamp non-finite {w}x{h} c{c} q{q}: {val}"
                                    );
                                }
                            }
                        } else {
                            assert_quads_eq(
                                &got_bad,
                                &want_bad,
                                &format!(
                                    "linear bad uv {w}x{h} {ws_mode:?}/{wt_mode:?} qm={qm:#x}"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}
