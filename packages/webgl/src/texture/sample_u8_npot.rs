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
    let taps = match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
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
    let taps = match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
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

/// Four RGBA8 texel words to channel-major float quads scaled by `scale`, without transposes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn rgba8_words_to_f32(words: [u32; 4], scale: Lane4) -> [Lane4; 4] {
    let w = u32x4(words[0], words[1], words[2], words[3]);
    let mask = i32x4_splat(0xff);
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

/// One active `CLAMP_TO_EDGE` nearest POT quad, with bound splats owned by the caller.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn nearest_pot_clamp_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    u: Lane4,
    v: Lane4,
    shift: u32,
    mask: usize,
    x_size: Lane4,
    y_size: Lane4,
    x_max: Lane4,
    y_max: Lane4,
    zero: Lane4,
    scale: Lane4,
) {
    let xs = clamp_nearest_taps_splat(u, x_size, x_max, zero);
    let ys = clamp_nearest_taps_splat(v, y_size, y_max, zero);
    let offsets = nearest_offsets(xs, ys, shift, mask);
    let words = [
        u32::from_le_bytes(pix[offsets[0]]),
        u32::from_le_bytes(pix[offsets[1]]),
        u32::from_le_bytes(pix[offsets[2]]),
        u32::from_le_bytes(pix[offsets[3]]),
    ];
    write_quad_into(out, q, rgba8_words_to_f32(words, scale));
}

/// One active `CLAMP_TO_EDGE` nearest NPOT quad on a precomputed row offset vector.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn nearest_npot_clamp_row_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    u: Lane4,
    rows: v128,
    last: usize,
    x_size: Lane4,
    x_max: Lane4,
    zero: Lane4,
    scale: Lane4,
) {
    let xs = clamp_nearest_taps_splat(u, x_size, x_max, zero);
    let offs = tap_array(i32x4_add(rows, xs));
    let words = [
        u32::from_le_bytes(pix[offs[0].min(last)]),
        u32::from_le_bytes(pix[offs[1].min(last)]),
        u32::from_le_bytes(pix[offs[2].min(last)]),
        u32::from_le_bytes(pix[offs[3].min(last)]),
    ];
    write_quad_into(out, q, rgba8_words_to_f32(words, scale));
}

/// One active `CLAMP_TO_EDGE` nearest NPOT quad, with bound splats owned by the caller.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn nearest_npot_clamp_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    u: Lane4,
    v: Lane4,
    row_v: v128,
    last: usize,
    x_size: Lane4,
    y_size: Lane4,
    x_max: Lane4,
    y_max: Lane4,
    zero: Lane4,
    scale: Lane4,
) {
    let ys = clamp_nearest_taps_splat(v, y_size, y_max, zero);
    let rows = i32x4_mul(ys, row_v);
    nearest_npot_clamp_row_quad(out, q, pix, u, rows, last, x_size, x_max, zero, scale);
}

/// Constant-V `CLAMP_TO_EDGE` nearest NPOT batch: resolves the shared row offsets once.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn sample_u8_nearest_npot_clamp_rows(
    pix: &[[u8; 4]],
    row: usize,
    xm: i32,
    ym: i32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) {
    let last = pix.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let x_size = Lane4::splat_f32((xm + 1) as f32);
    let y_size = Lane4::splat_f32((ym + 1) as f32);
    let x_max = Lane4::splat_f32(xm as f32);
    let y_max = Lane4::splat_f32(ym as f32);
    let zero = Lane4::zero();
    let row_v = i32x4_splat(row as i32);
    let ys = clamp_nearest_taps_splat(v.0[0], y_size, y_max, zero);
    let rows = i32x4_mul(ys, row_v);
    for q in 0..4 {
        nearest_npot_clamp_row_quad(out, q, pix, u.0[q], rows, last, x_size, x_max, zero, scale);
    }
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

/// Integer taps for one axis of a plain NPOT rule, with the kind fixed at compile time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn npot_axis_plain<const KIND: u8>(fl: Lane4, bound: i32) -> Option<(Tap4, Tap4)> {
    if KIND == NPOT_KIND_REPEAT {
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
    } else if KIND == NPOT_KIND_POT_REPEAT {
        Some(pot_axis_plain::<true>(fl, i32x4_splat(bound)))
    } else {
        Some(pot_axis_plain::<false>(fl, i32x4_splat(bound)))
    }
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
    if XK == NPOT_KIND_CLAMP && YK == NPOT_KIND_CLAMP {
        return Some((clamp_linear_taps(u, x_bound), clamp_linear_taps(v, y_bound)));
    }
    let half = Lane4::splat_f32(0.5);
    let x = u
        .mul(Lane4::splat_f32(npot_axis_size(XK, x_bound) as f32))
        .sub(half);
    let y = v
        .mul(Lane4::splat_f32(npot_axis_size(YK, y_bound) as f32))
        .sub(half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = npot_axis_plain::<XK>(flx, x_bound)?;
    let (y0, y1) = npot_axis_plain::<YK>(fly, y_bound)?;
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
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
        TapRule {
            kind: TapKind::NpotMirror,
            bound: size,
        }
        .npot_mirror_taps(x)
    }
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
        let (Some(x), Some(y)) = (
            mirror_axis_taps::<XPOT>(x_size, u.0[q]),
            mirror_axis_taps::<YPOT>(y_size, v.0[q]),
        ) else {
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
    xk: u8,
) -> bool {
    if YK == NPOT_KIND_CLAMP && qm == 0xF && v_rows_uniform(v) {
        debug_assert_eq!(xk, XK);
        let idx = (xk & 3) as usize;
        if NPOT_LINEAR_ZERO[idx](pix, x_bound, y_bound, row, u, v, out) {
            return true;
        }
        return NPOT_LINEAR_ROWS[idx](pix, x_bound, y_bound, row, u, v, out);
    }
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

/// Runtime-indexed table of the row-hoisted Clamp-Y NPOT linear arms.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type NpotLinearRowsFn =
    fn(&[[u8; 4]], i32, i32, usize, &Lane16, &Lane16, &mut [Lane16; 4]) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_LINEAR_ROWS: [NpotLinearRowsFn; 4] = [
    sample_u8_linear_npot_4quads_rows::<NPOT_KIND_POT_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_rows::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_rows::<NPOT_KIND_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_rows::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const NPOT_LINEAR_ZERO: [NpotLinearRowsFn; 4] = [
    sample_u8_linear_npot_4quads_zero::<NPOT_KIND_POT_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_zero::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_zero::<NPOT_KIND_REPEAT, NPOT_KIND_CLAMP>,
    sample_u8_linear_npot_4quads_zero::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>,
];

/// Constant-V NPOT linear batch: single-texel path when every weight is 0 or 256.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_zero<const XK: u8, const YK: u8>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let both_clamp = XK == NPOT_KIND_CLAMP && YK == NPOT_KIND_CLAMP;
    let (y0, y1, fy) = if both_clamp {
        clamp_linear_taps(v.0[0], y_bound)
    } else {
        let Some(y) = npot_axis_plain_taps::<YK>(y_bound, v.0[0]) else {
            return false;
        };
        y
    };
    let wy = fixed_weights4(fy);
    let zero_i = i32x4_splat(0);
    let wy_zero = i32x4_eq(wy, zero_i);
    let wy_full = i32x4_eq(wy, i32x4_splat(256));
    let y_same = i32x4_eq(y0, y1);
    if !Lane4(v128_or(v128_or(y_same, wy_zero), wy_full)).mask_all() {
        return false;
    }
    let row_v = i32x4_splat(row as i32);
    let (r0, r1) = (i32x4_mul(y0, row_v), i32x4_mul(y1, row_v));
    let rows = lane_select_i32(r0, r1, wy_zero);
    let last = pix.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let texel = |index: usize| u32::from_le_bytes(pix[index.min(last)]);
    for q in 0..4 {
        let (x0, x1, fx) = if both_clamp {
            clamp_linear_taps(u.0[q], x_bound)
        } else {
            let Some(x) = npot_axis_plain_taps::<XK>(x_bound, u.0[q]) else {
                return false;
            };
            x
        };
        let wx = fixed_weights4(fx);
        let wx_zero = i32x4_eq(wx, zero_i);
        let wx_full = i32x4_eq(wx, i32x4_splat(256));
        if !Lane4(v128_or(wx_zero, wx_full)).mask_all() {
            return false;
        }
        let xs = lane_select_i32(x0, x1, wx_zero);
        let idx = i32x4_add(rows, xs);
        let words = [
            texel(tap_lane::<0>(idx)),
            texel(tap_lane::<1>(idx)),
            texel(tap_lane::<2>(idx)),
            texel(tap_lane::<3>(idx)),
        ];
        write_quad_into(out, q, rgba8_words_to_f32(words, scale));
    }
    true
}

/// Constant-V NPOT linear batch with Clamp Y: resolves the shared V taps once.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_rows<const XK: u8, const YK: u8>(
    pix: &[[u8; 4]],
    x_bound: i32,
    y_bound: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let both_clamp = XK == NPOT_KIND_CLAMP && YK == NPOT_KIND_CLAMP;
    let (y0, y1, fy) = if both_clamp {
        clamp_linear_taps(v.0[0], y_bound)
    } else {
        let Some(y) = npot_axis_plain_taps::<YK>(y_bound, v.0[0]) else {
            return false;
        };
        y
    };
    let row_v = i32x4_splat(row as i32);
    let (r0, r1) = (i32x4_mul(y0, row_v), i32x4_mul(y1, row_v));
    let wy = fixed_weights4(fy);
    let zero_i = i32x4_splat(0);
    let wy_zero = i32x4_eq(wy, zero_i);
    let wy_full = i32x4_eq(wy, i32x4_splat(256));
    let y_same = i32x4_eq(y0, y1);
    let single_row = Lane4(v128_or(v128_or(y_same, wy_zero), wy_full)).mask_all();
    let last = pix.len() - 1;
    let texel = |index: usize| u32::from_le_bytes(pix[index.min(last)]);
    if single_row {
        let rows = lane_select_i32(r0, r1, wy_zero);
        let scale = Lane4::splat_f32(INV_255_65536);
        for q in 0..4 {
            let (x0, x1, fx) = if both_clamp {
                clamp_linear_taps(u.0[q], x_bound)
            } else {
                let Some(x) = npot_axis_plain_taps::<XK>(x_bound, u.0[q]) else {
                    return false;
                };
                x
            };
            let wx = fixed_weights4(fx);
            let idx0 = i32x4_add(rows, x0);
            let idx1 = i32x4_add(rows, x1);
            let p0 = [
                texel(tap_lane::<0>(idx0)),
                texel(tap_lane::<1>(idx0)),
                texel(tap_lane::<2>(idx0)),
                texel(tap_lane::<3>(idx0)),
            ];
            let p1 = [
                texel(tap_lane::<0>(idx1)),
                texel(tap_lane::<1>(idx1)),
                texel(tap_lane::<2>(idx1)),
                texel(tap_lane::<3>(idx1)),
            ];
            let px = bilerp_rgba8_row_quad(p0, p1, wx);
            write_quad_into(out, q, core::array::from_fn(|c| px[c].mul(scale)));
        }
        return true;
    }
    let scale = Lane4::splat_f32(INV_255_65536);
    for q in 0..4 {
        let (x0, x1, fx) = if both_clamp {
            clamp_linear_taps(u.0[q], x_bound)
        } else {
            let Some(x) = npot_axis_plain_taps::<XK>(x_bound, u.0[q]) else {
                return false;
            };
            x
        };
        let wx = fixed_weights4(fx);
        let idx00 = i32x4_add(r0, x0);
        let idx10 = i32x4_add(r0, x1);
        let idx01 = i32x4_add(r1, x0);
        let idx11 = i32x4_add(r1, x1);
        let p00 = [
            texel(tap_lane::<0>(idx00)),
            texel(tap_lane::<1>(idx00)),
            texel(tap_lane::<2>(idx00)),
            texel(tap_lane::<3>(idx00)),
        ];
        let p10 = [
            texel(tap_lane::<0>(idx10)),
            texel(tap_lane::<1>(idx10)),
            texel(tap_lane::<2>(idx10)),
            texel(tap_lane::<3>(idx10)),
        ];
        let p01 = [
            texel(tap_lane::<0>(idx01)),
            texel(tap_lane::<1>(idx01)),
            texel(tap_lane::<2>(idx01)),
            texel(tap_lane::<3>(idx01)),
        ];
        let p11 = [
            texel(tap_lane::<0>(idx11)),
            texel(tap_lane::<1>(idx11)),
            texel(tap_lane::<2>(idx11)),
            texel(tap_lane::<3>(idx11)),
        ];
        let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
        write_quad_into(out, q, core::array::from_fn(|c| px[c].mul(scale)));
    }
    true
}

/// One axis's bilinear taps for a plain NPOT rule, matching `fast_taps_npot_pair`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_axis_plain_taps<const KIND: u8>(bound: i32, c: Lane4) -> Option<QuadAxis> {
    let half = Lane4::splat_f32(0.5);
    let x = c
        .mul(Lane4::splat_f32(npot_axis_size(KIND, bound) as f32))
        .sub(half);
    let fl = x.floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (t0, t1) = npot_axis_plain::<KIND>(fl, bound)?;
    Some((t0, t1, x.sub(fl)))
}

/// Horizontal fixed-point blend of one RGBA8 row, matching `bilerp_rgba8_quad` when the
/// top and bottom rows are identical: each channel is the u16 lerp shifted up by 8.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bilerp_rgba8_row_quad(p0: [u32; 4], p1: [u32; 4], wx1: Weight4) -> [Lane4; 4] {
    let c0 = u32x4(p0[0], p0[1], p0[2], p0[3]);
    let c1 = u32x4(p1[0], p1[1], p1[2], p1[3]);
    let wdup = v128_or(wx1, i32x4_shl(wx1, 16));
    let wx01 = i32x4_shuffle::<0, 0, 1, 1>(wdup, wdup);
    let top01 = i16x8_add(
        i16x8_shl(u16x8_extend_low_u8x16(c0), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_low_u8x16(c1), u16x8_extend_low_u8x16(c0)),
            wx01,
        ),
    );
    let wx23 = i32x4_shuffle::<2, 2, 3, 3>(wdup, wdup);
    let top23 = i16x8_add(
        i16x8_shl(u16x8_extend_high_u8x16(c0), 8),
        i16x8_mul(
            i16x8_sub(u16x8_extend_high_u8x16(c1), u16x8_extend_high_u8x16(c0)),
            wx23,
        ),
    );
    let lo_mask = i32x4_splat(0xffff);
    let r01_lo = i32x4_shl(v128_and(top01, lo_mask), 8);
    let r01_hi = i32x4_shl(u32x4_shr(top01, 16), 8);
    let r23_lo = i32x4_shl(v128_and(top23, lo_mask), 8);
    let r23_hi = i32x4_shl(u32x4_shr(top23, 16), 8);
    [
        Lane4(f32x4_convert_i32x4(i32x4_shuffle::<0, 2, 4, 6>(
            r01_lo, r23_lo,
        ))),
        Lane4(f32x4_convert_i32x4(i32x4_shuffle::<0, 2, 4, 6>(
            r01_hi, r23_hi,
        ))),
        Lane4(f32x4_convert_i32x4(i32x4_shuffle::<1, 3, 5, 7>(
            r01_lo, r23_lo,
        ))),
        Lane4(f32x4_convert_i32x4(i32x4_shuffle::<1, 3, 5, 7>(
            r01_hi, r23_hi,
        ))),
    ]
}

/// Runtime-indexed table of the const-specialized NPOT linear arms; keeps `wasm-opt -O3`
/// from inlining all nine quad loops into the batch entry.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type NpotLinearPlainFn =
    fn(&[[u8; 4]], i32, i32, usize, &Lane16, &Lane16, u8, &mut [Lane16; 4], u8) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type NpotLinearMirrorFn =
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
pub(super) const NPOT_LINEAR_MIRROR: [NpotLinearMirrorFn; 4] = [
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
        let ok = NPOT_LINEAR_PLAIN[idx](pix, xb, yb, row, u, v, qm, out, xk);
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
    if count == 0 {
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let Some(pix) = pixels.get(..count) else {
        NPOT_NEAREST_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    let last = pix.len() - 1;
    let row = w as usize;
    let scale = Lane4::splat_f32(INV_255);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (AxisWrap::Clamp(xm), AxisWrap::Clamp(ym)) = (ws, wt) {
        if qm == 0xF && v_rows_uniform(v) {
            sample_u8_nearest_npot_clamp_rows(pix, row, xm, ym, u, v, out);
            return;
        }
        let x_size = Lane4::splat_f32((xm + 1) as f32);
        let y_size = Lane4::splat_f32((ym + 1) as f32);
        let x_max = Lane4::splat_f32(xm as f32);
        let y_max = Lane4::splat_f32(ym as f32);
        let zero = Lane4::zero();
        let row_v = i32x4_splat(row as i32);
        if qm & 1 != 0 {
            nearest_npot_clamp_quad(
                out, 0, pix, u.0[0], v.0[0], row_v, last, x_size, y_size, x_max, y_max, zero, scale,
            );
        }
        if qm & 2 != 0 {
            nearest_npot_clamp_quad(
                out, 1, pix, u.0[1], v.0[1], row_v, last, x_size, y_size, x_max, y_max, zero, scale,
            );
        }
        if qm & 4 != 0 {
            nearest_npot_clamp_quad(
                out, 2, pix, u.0[2], v.0[2], row_v, last, x_size, y_size, x_max, y_max, zero, scale,
            );
        }
        if qm & 8 != 0 {
            nearest_npot_clamp_quad(
                out, 3, pix, u.0[3], v.0[3], row_v, last, x_size, y_size, x_max, y_max, zero, scale,
            );
        }
        return;
    }
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        let fb = usize::from(qm & 1 != 0);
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
            let fb = usize::from(qm & 1 != 0);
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
    if count == 0 {
        NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let Some(pix) = pixels.get(..count) else {
        NPOT_POT_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
        return;
    };
    let shift = w.trailing_zeros();
    let mask = count - 1;
    let scale = Lane4::splat_f32(INV_255);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let gather = |offsets: [usize; 4]| {
            let words = [
                u32::from_le_bytes(pix[offsets[0]]),
                u32::from_le_bytes(pix[offsets[1]]),
                u32::from_le_bytes(pix[offsets[2]]),
                u32::from_le_bytes(pix[offsets[3]]),
            ];
            rgba8_words_to_f32(words, scale)
        };
        if let (FastWrap::Clamp(xm), FastWrap::Clamp(ym)) = (ws, wt) {
            let x_size = Lane4::splat_f32((xm + 1) as f32);
            let y_size = Lane4::splat_f32((ym + 1) as f32);
            let x_max = Lane4::splat_f32(xm as f32);
            let y_max = Lane4::splat_f32(ym as f32);
            let zero = Lane4::zero();
            if qm & 1 != 0 {
                nearest_pot_clamp_quad(
                    out, 0, pix, u.0[0], v.0[0], shift, mask, x_size, y_size, x_max, y_max, zero,
                    scale,
                );
            }
            if qm & 2 != 0 {
                nearest_pot_clamp_quad(
                    out, 1, pix, u.0[1], v.0[1], shift, mask, x_size, y_size, x_max, y_max, zero,
                    scale,
                );
            }
            if qm & 4 != 0 {
                nearest_pot_clamp_quad(
                    out, 2, pix, u.0[2], v.0[2], shift, mask, x_size, y_size, x_max, y_max, zero,
                    scale,
                );
            }
            if qm & 8 != 0 {
                nearest_pot_clamp_quad(
                    out, 3, pix, u.0[3], v.0[3], shift, mask, x_size, y_size, x_max, y_max, zero,
                    scale,
                );
            }
            return;
        }
        let x_size = Lane4::splat_f32(ws.size() as f32);
        let y_size = Lane4::splat_f32(wt.size() as f32);
        let limit = Lane4::splat_f32(1e9);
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
            write_quad_into(out, q, gather(offsets));
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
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

    #[test]
    fn zero_weight_scale_matches_fixed_point_scale_for_every_byte() {
        for b in 0..=255u8 {
            let direct = (f32::from(b) * INV_255).to_bits();
            let fixed = ((u32::from(b) * 65536) as f32 * INV_255_65536).to_bits();
            assert_eq!(direct, fixed, "byte {b}");
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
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

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn reference_linear_plain<const XK: u8, const YK: u8>(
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
            let Some((x, y)) = fast_taps_npot_pair::<XK, YK>(x_bound, y_bound, u.0[q], v.0[q])
            else {
                return false;
            };
            blend_quad_npot_into(out, q, pix, row, x, y);
        }
        true
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn reference_nearest_clamp(
        pix: &[[u8; 4]],
        w: usize,
        h: usize,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        let last = pix.len() - 1;
        let scale = Lane4::splat_f32(INV_255);
        let x_size = Lane4::splat_f32(w as f32);
        let y_size = Lane4::splat_f32(h as f32);
        let x_max = Lane4::splat_f32((w - 1) as f32);
        let y_max = Lane4::splat_f32((h - 1) as f32);
        let zero = Lane4::zero();
        let row_v = i32x4_splat(w as i32);
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            nearest_npot_clamp_quad(
                out, q, pix, u.0[q], v.0[q], row_v, last, x_size, y_size, x_max, y_max, zero, scale,
            );
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn assert_bits_eq(got: &[Lane16; 4], want: &[Lane16; 4], case: &str) {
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

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn weights_are_extreme(weights: Weight4) -> bool {
        tap_array(weights).iter().all(|&w| w == 0 || w == 256)
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn uv_at(t: f32, size: usize) -> f32 {
        (t + 0.5) / size as f32
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn quad_row(w: usize, h: usize, x0: usize, y0: usize) -> (Lane16, Lane16) {
        let wf = w as f32;
        let hf = h as f32;
        let u = Lane16(core::array::from_fn(|q| {
            let x = (x0 + q * 2) as f32;
            Lane4::from_f32s(
                (x + 0.5) / wf,
                (x + 1.5) / wf,
                (x + 0.5) / wf,
                (x + 1.5) / wf,
            )
        }));
        let vt = (y0 as f32 + 0.5) / hf;
        let vb = (y0 as f32 + 1.5) / hf;
        let vq = Lane4::from_f32s(vt, vt, vb, vb);
        (u, Lane16([vq; 4]))
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn batch_uvs(w: usize, h: usize, tx: f32, ty0: f32, ty1: f32, step: f32) -> (Lane16, Lane16) {
        let u = Lane16(core::array::from_fn(|q| {
            let x = tx + (q * 2) as f32 * step;
            let a = uv_at(x, w);
            let b = uv_at(x + step, w);
            Lane4::from_f32s(a, b, a, b)
        }));
        let vt = uv_at(ty0, h);
        let vb = uv_at(ty1, h);
        let vq = Lane4::from_f32s(vt, vt, vb, vb);
        (u, Lane16([vq; 4]))
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn npot_linear_clamp_rows_1to1_matches_reference() {
        let dims = [(13usize, 7usize), (800, 600), (1280, 720)];
        for (w, h) in dims {
            let pix = pixels(w, h);
            let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
            let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
            let (xb, yb) = (w as i32 - 1, h as i32 - 1);
            let xs: &[usize] = match w {
                13 => &[0, 2, 4, 6, 8],
                800 => &[0, 24, 104, 220, 246, 524, 796],
                _ => &[0, 2, 636, 1272, 1276],
            };
            let ys: &[usize] = match h {
                7 => &[0, 2, 4, 6],
                600 => &[0, 24, 126, 252, 596, 598],
                _ => &[0, 1, 56, 58, 359, 717, 718],
            };
            for &y0 in ys {
                for &x0 in xs {
                    let (u, v) = quad_row(w, h, x0, y0);
                    assert!(v_rows_uniform(&v), "{w}x{h} at ({x0}, {y0})");
                    let (_, _, fy) = clamp_linear_taps(v.0[0], yb);
                    assert!(
                        weights_are_extreme(fixed_weights4(fy)),
                        "{w}x{h} y weight at {y0}"
                    );
                    for q in 0..4 {
                        let (_, _, fx) = clamp_linear_taps(u.0[q], xb);
                        assert!(
                            weights_are_extreme(fixed_weights4(fx)),
                            "{w}x{h} x weight at ({x0}, {y0}) q{q}"
                        );
                    }
                    let mut got = [Lane16::zero(); 4];
                    let mut want = [Lane16::zero(); 4];
                    sample_u8_linear_npot_4quads(
                        &pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got,
                    );
                    assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
                        &pix, xb, yb, w, &u, &v, 0xF, &mut want
                    ));
                    let case = format!("1:1 {w}x{h} at ({x0}, {y0})");
                    assert_bits_eq(&got, &want, &case);
                    for q in 0..4 {
                        for l in 0..4 {
                            let x = (x0 + q * 2 + (l & 1)).min(w - 1);
                            let y = (y0 + (l >> 1)).min(h - 1);
                            let texel = pix[y * w + x];
                            let expect: [u32; 4] =
                                core::array::from_fn(|c| (f32::from(texel[c]) * INV_255).to_bits());
                            let have: [u32; 4] = core::array::from_fn(|c| got[c].0[q].to_bits()[l]);
                            assert_eq!(have, expect, "{case} q{q} lane {l}");
                        }
                    }
                }
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn npot_linear_clamp_rows_fractional_matches_reference() {
        let dims = [(13usize, 7usize), (800, 600), (1280, 720)];
        for (w, h) in dims {
            let pix = pixels(w, h);
            let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
            let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
            let (xb, yb) = (w as i32 - 1, h as i32 - 1);
            let (full_top, full_bot) = match h {
                7 => (1.3, 2.7),
                _ => (10.3, 11.3),
            };
            let (single_top, single_bot) = match h {
                7 => (0.0, 1.0),
                600 => (24.0, 25.0),
                _ => (56.0, 57.0),
            };
            let patterns = [
                // Full vertical blend: distinct rows and non-extreme weights.
                batch_uvs(w, h, 2.3, full_top, full_bot, 0.7),
                // Single source row with fractional X: horizontal-only blend.
                batch_uvs(w, h, 2.3, single_top, single_bot, 0.7),
                // Clamped right and bottom edges with fractional coordinates.
                batch_uvs(w, h, w as f32 - 4.3, h as f32 - 2.3, h as f32 - 0.7, 0.7),
            ];
            for (idx, (u, v)) in patterns.iter().enumerate() {
                assert!(v_rows_uniform(v), "{w}x{h} pattern {idx}");
                let mut got = [Lane16::zero(); 4];
                let mut want = [Lane16::zero(); 4];
                sample_u8_linear_npot_4quads(&pix, w as u32, h as u32, ws, wt, u, v, 0xF, &mut got);
                assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
                    &pix, xb, yb, w, u, v, 0xF, &mut want
                ));
                assert_bits_eq(&got, &want, &format!("fractional {w}x{h} pattern {idx}"));
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn npot_linear_clamp_rows_negative_controls() {
        let (w, h) = (13usize, 7usize);
        let pix = pixels(w, h);
        let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
        let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
        let (xb, yb) = (w as i32 - 1, h as i32 - 1);
        let (u, v) = batch_uvs(w, h, 2.3, 1.3, 2.7, 0.7);
        let mut split_quads = v;
        split_quads.0[2] = Lane4::from_f32s(0.2, 0.2, 0.5, 0.5);
        let unpaired = Lane16([Lane4::from_f32s(0.2, 0.3, 0.5, 0.6); 4]);
        for bad_v in [split_quads, unpaired] {
            assert!(!v_rows_uniform(&bad_v));
            let mut got = [Lane16::zero(); 4];
            let mut want = [Lane16::zero(); 4];
            sample_u8_linear_npot_4quads(
                &pix, w as u32, h as u32, ws, wt, &u, &bad_v, 0xF, &mut got,
            );
            assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
                &pix, xb, yb, w, &u, &bad_v, 0xF, &mut want
            ));
            assert_bits_eq(&got, &want, "non-uniform V");
        }
        for qm in [0x5u8, 0xA, 0x1, 0xE] {
            let mut got = [Lane16::splat_f32(-7.0); 4];
            let mut want = [Lane16::splat_f32(-7.0); 4];
            sample_u8_linear_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, qm, &mut got);
            assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
                &pix, xb, yb, w, &u, &v, qm, &mut want
            ));
            assert_bits_eq(&got, &want, &format!("partial qm {qm:#x}"));
        }
        let oob_u = Lane16([
            Lane4::from_f32s(-0.25, -1.5, 1.25, 2.5),
            Lane4::from_f32s(-1e-7, 0.0, 1.0, 1.0 - 1e-7),
            Lane4::from_f32s(-0.5, 1.5, 0.5, 0.75),
            Lane4::from_f32s(2.0, -2.0, 1.01, -0.01),
        ]);
        let oob_v = Lane16([Lane4::from_f32s(-0.25, -0.25, 1.25, 1.25); 4]);
        assert!(v_rows_uniform(&oob_v));
        let mut got = [Lane16::zero(); 4];
        let mut want = [Lane16::zero(); 4];
        sample_u8_linear_npot_4quads(
            &pix, w as u32, h as u32, ws, wt, &oob_u, &oob_v, 0xF, &mut got,
        );
        assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_CLAMP>(
            &pix, xb, yb, w, &oob_u, &oob_v, 0xF, &mut want
        ));
        assert_bits_eq(&got, &want, "out-of-range UVs");
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn npot_linear_clamp_rows_wrap_controls_match_generic() {
        let (w, h) = (13usize, 7usize);
        let pix = pixels(w, h);
        let (xb, yb) = (w as i32 - 1, h as i32 - 1);
        let (u, v) = batch_uvs(w, h, 2.3, 1.3, 2.7, 0.7);
        let ws = axis_wrap(w as u32, WrapMode::Repeat);
        let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
        let mut got = [Lane16::zero(); 4];
        let mut want = [Lane16::zero(); 4];
        sample_u8_linear_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got);
        assert!(reference_linear_plain::<NPOT_KIND_REPEAT, NPOT_KIND_CLAMP>(
            &pix, w as i32, yb, w, &u, &v, 0xF, &mut want
        ));
        assert_bits_eq(&got, &want, "NPOT repeat X, clamp Y");
        let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
        let wt = axis_wrap(h as u32, WrapMode::Repeat);
        let mut got = [Lane16::zero(); 4];
        let mut want = [Lane16::zero(); 4];
        sample_u8_linear_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got);
        assert!(reference_linear_plain::<NPOT_KIND_CLAMP, NPOT_KIND_REPEAT>(
            &pix, xb, h as i32, w, &u, &v, 0xF, &mut want
        ));
        assert_bits_eq(&got, &want, "clamp X, NPOT repeat Y");
        let (pw, ph) = (8usize, 13usize);
        let ppix = pixels(pw, ph);
        let (pu, pv) = batch_uvs(pw, ph, 2.3, 1.3, 2.7, 0.7);
        let pws = axis_wrap(pw as u32, WrapMode::Repeat);
        let pwt = axis_wrap(ph as u32, WrapMode::ClampToEdge);
        let mut pgot = [Lane16::zero(); 4];
        let mut pwant = [Lane16::zero(); 4];
        sample_u8_linear_npot_4quads(
            &ppix, pw as u32, ph as u32, pws, pwt, &pu, &pv, 0xF, &mut pgot,
        );
        assert!(reference_linear_plain::<
            NPOT_KIND_POT_REPEAT,
            NPOT_KIND_CLAMP,
        >(
            &ppix,
            pw as i32 - 1,
            ph as i32 - 1,
            pw,
            &pu,
            &pv,
            0xF,
            &mut pwant
        ));
        assert_bits_eq(&pgot, &pwant, "POT repeat X, clamp Y");
        let wraps = [
            (WrapMode::MirroredRepeat, WrapMode::ClampToEdge),
            (WrapMode::ClampToEdge, WrapMode::MirroredRepeat),
            (WrapMode::MirroredRepeat, WrapMode::MirroredRepeat),
            (WrapMode::Repeat, WrapMode::Repeat),
        ];
        for (s, t) in wraps {
            let ws = axis_wrap(w as u32, s);
            let wt = axis_wrap(h as u32, t);
            let mut got = [Lane16::zero(); 4];
            let mut want = [Lane16::zero(); 4];
            sample_u8_linear_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got);
            sample_u8_linear_npot_4quads_short(
                &pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut want,
            );
            assert_bits_eq(&got, &want, &format!("wrap {s:?}/{t:?}"));
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn npot_nearest_clamp_rows_match_reference() {
        let dims = [(13usize, 7usize), (800, 600), (1280, 720)];
        for (w, h) in dims {
            let pix = pixels(w, h);
            let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
            let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
            let xs: &[usize] = match w {
                13 => &[0, 4, 8],
                800 => &[0, 24, 220, 796],
                _ => &[0, 636, 1276],
            };
            let ys: &[usize] = match h {
                7 => &[0, 4, 6],
                600 => &[0, 24, 252, 598],
                _ => &[0, 56, 718],
            };
            for &y0 in ys {
                for &x0 in xs {
                    let (u, v) = quad_row(w, h, x0, y0);
                    let mut got = [Lane16::zero(); 4];
                    let mut want = [Lane16::zero(); 4];
                    sample_u8_nearest_npot_4quads(
                        &pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got,
                    );
                    reference_nearest_clamp(&pix, w, h, &u, &v, 0xF, &mut want);
                    assert_bits_eq(&got, &want, &format!("nearest 1:1 {w}x{h} ({x0},{y0})"));
                }
            }
            let (u, v) = batch_uvs(w, h, 2.3, 1.3, 2.7, 0.7);
            let mut got = [Lane16::zero(); 4];
            let mut want = [Lane16::zero(); 4];
            sample_u8_nearest_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got);
            reference_nearest_clamp(&pix, w, h, &u, &v, 0xF, &mut want);
            assert_bits_eq(&got, &want, &format!("nearest fractional {w}x{h}"));
        }
        let (w, h) = (13usize, 7usize);
        let pix = pixels(w, h);
        let ws = axis_wrap(w as u32, WrapMode::ClampToEdge);
        let wt = axis_wrap(h as u32, WrapMode::ClampToEdge);
        let (u, v) = batch_uvs(w, h, 2.3, 1.3, 2.7, 0.7);
        let mut split_quads = v;
        split_quads.0[1] = Lane4::from_f32s(0.2, 0.2, 0.5, 0.5);
        let unpaired = Lane16([Lane4::from_f32s(0.2, 0.3, 0.5, 0.6); 4]);
        for bad_v in [split_quads, unpaired] {
            assert!(!v_rows_uniform(&bad_v));
            let mut got = [Lane16::zero(); 4];
            let mut want = [Lane16::zero(); 4];
            sample_u8_nearest_npot_4quads(
                &pix, w as u32, h as u32, ws, wt, &u, &bad_v, 0xF, &mut got,
            );
            reference_nearest_clamp(&pix, w, h, &u, &bad_v, 0xF, &mut want);
            assert_bits_eq(&got, &want, "nearest non-uniform V");
        }
        for qm in [0x5u8, 0xA, 0x1, 0xE] {
            let mut got = [Lane16::splat_f32(-7.0); 4];
            let mut want = [Lane16::splat_f32(-7.0); 4];
            sample_u8_nearest_npot_4quads(&pix, w as u32, h as u32, ws, wt, &u, &v, qm, &mut got);
            reference_nearest_clamp(&pix, w, h, &u, &v, qm, &mut want);
            assert_bits_eq(&got, &want, &format!("nearest partial qm {qm:#x}"));
        }
        let oob_u = Lane16([
            Lane4::from_f32s(-0.25, -1.5, 1.25, 2.5),
            Lane4::from_f32s(-1e-7, 0.0, 1.0, 1.0 - 1e-7),
            Lane4::from_f32s(-0.5, 1.5, 0.5, 0.75),
            Lane4::from_f32s(2.0, -2.0, 1.01, -0.01),
        ]);
        let oob_v = Lane16([Lane4::from_f32s(-0.25, -0.25, 1.25, 1.25); 4]);
        let mut got = [Lane16::zero(); 4];
        let mut want = [Lane16::zero(); 4];
        sample_u8_nearest_npot_4quads(
            &pix, w as u32, h as u32, ws, wt, &oob_u, &oob_v, 0xF, &mut got,
        );
        reference_nearest_clamp(&pix, w, h, &oob_u, &oob_v, 0xF, &mut want);
        assert_bits_eq(&got, &want, "nearest out-of-range UVs");
        for s in [WrapMode::Repeat, WrapMode::MirroredRepeat] {
            for t in [WrapMode::Repeat, WrapMode::MirroredRepeat] {
                let ws = axis_wrap(w as u32, s);
                let wt = axis_wrap(h as u32, t);
                let mut got = [Lane16::zero(); 4];
                let mut want = [Lane16::zero(); 4];
                sample_u8_nearest_npot_4quads(
                    &pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut got,
                );
                sample_u8_nearest_npot_4quads_short(
                    &pix, w as u32, h as u32, ws, wt, &u, &v, 0xF, &mut want,
                );
                assert_bits_eq(&got, &want, &format!("nearest wrap {s:?}/{t:?}"));
            }
        }
    }
}
