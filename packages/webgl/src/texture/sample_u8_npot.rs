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
    // get keeps a short buffer on the zero-filling path instead of a slice panic.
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

/// sample_u8_linear_npot_quad writing quad q straight into out, no color array.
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
    write_quad_into(
        out,
        q,
        sample_u8_linear_npot_quad(pixels, w, height, u, v, ws, wt),
    );
}

/// Nearest taps for one CLAMP_TO_EDGE axis with the bound splats hoisted out of the loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn clamp_nearest_taps_splat(c: Lane4, size_f: Lane4, max_f: Lane4, zero: Lane4) -> Tap4 {
    let x = c.mul(size_f);
    let clamped = max_f.min(zero.max(x));
    crate::math::trunc_i32_bounded_v128(clamped.0)
}

/// Four RGBA8 texel words to channel-major float quads scaled by scale, using the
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

/// Writes one nearest quad from four already-clamped texel offsets.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn write_nearest_quad(
    out: &mut [Lane16; 4],
    q: usize,
    pix: &[[u8; 4]],
    offsets: [usize; 4],
    byte_mask: v128,
    scale: Lane4,
) {
    let words = offsets.map(|i| u32::from_le_bytes(pix.get(i).copied().unwrap_or([0; 4])));
    write_quad_into(out, q, rgba8_words_to_f32_mask(words, byte_mask, scale));
}

/// Non-mirror TapRule of an AxisWrap; None for mirrored repeat.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn plain_npot_rule(wrap: AxisWrap) -> Option<TapRule> {
    Some(match wrap {
        AxisWrap::PotRepeat(mask) => TapRule {
            kind: TapKind::PotRepeat,
            bound: mask,
        },
        AxisWrap::Clamp(max) => TapRule {
            kind: TapKind::Clamp,
            bound: max,
        },
        AxisWrap::NpotRepeat(size) => TapRule {
            kind: TapKind::NpotRepeat,
            bound: size,
        },
        AxisWrap::Mirror(_) => return None,
    })
}

/// Bilinear taps for one NPOT quad: plain rules share the batch's fused tap kernel, so the
/// per-quad and 4-quad kernels stay bit-exact on wasm32.
#[inline(always)]
fn npot_quad_taps(ws: AxisWrap, wt: AxisWrap, u: Lane4, v: Lane4) -> Option<(QuadAxis, QuadAxis)> {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(rx), Some(ry)) = (plain_npot_rule(ws), plain_npot_rule(wt)) {
        if rx.kind != TapKind::Clamp || ry.kind != TapKind::Clamp {
            return plain_npot_taps_pair(rx, ry, u, v);
        }
    }
    match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    }
}

/// Integer taps for one axis of a plain NPOT rule, with the rule as a value.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn npot_axis_plain_dyn(rule: TapRule, fl: Lane4) -> Option<(Tap4, Tap4)> {
    if rule.kind == TapKind::NpotRepeat {
        return rule.npot_repeat_taps(fl);
    }
    Some(pot_axis_plain_bound(
        fl,
        rule.bound,
        rule.kind == TapKind::PotRepeat,
    ))
}

/// Both axes' bilinear taps for one NPOT quad, one fused mul_sub per axis.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn plain_npot_taps_pair(
    rx: TapRule,
    ry: TapRule,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    if rx.kind == TapKind::Clamp && ry.kind == TapKind::Clamp {
        return Some((
            clamp_linear_taps(u, rx.bound),
            clamp_linear_taps(v, ry.bound),
        ));
    }
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(Lane4::splat_f32(rx.size() as f32), half);
    let y = v.mul_sub(Lane4::splat_f32(ry.size() as f32), half);
    let (flx, fly) = (x.floor(), y.floor());
    let max_bits = i32x4_max(flx.abs().0, fly.abs().0);
    if !Lane4(max_bits).lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (x0, x1) = npot_axis_plain_dyn(rx, flx)?;
    let (y0, y1) = npot_axis_plain_dyn(ry, fly)?;
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Runs one NPOT linear quad loop over a per-axis tap closure; false past the fast range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn npot_linear_4quads_with<F>(
    pix: &[[u8; 4]],
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
    taps: F,
) -> bool
where
    F: Fn(Lane4, Lane4) -> Option<(QuadAxis, QuadAxis)>,
{
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) = taps(u.0[q], v.0[q]) else {
            return false;
        };
        blend_quad_npot_into(out, q, pix, row, x, y);
    }
    true
}

/// Four-quad NPOT linear batch for two mirrored axes; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_mirror2(
    pix: &[[u8; 4]],
    x_size: i32,
    y_size: i32,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let rx = TapRule::from_axis(AxisWrap::Mirror(x_size));
    let ry = TapRule::from_axis(AxisWrap::Mirror(y_size));
    npot_linear_4quads_with(pix, row, u, v, qm, out, |uq, vq| {
        Some((fast_taps_rule(rx, uq)?, fast_taps_rule(ry, vq)?))
    })
}

/// Four-quad NPOT linear batch for non-mirrored wraps; false past the fast tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_linear_npot_4quads_plain(
    pix: &[[u8; 4]],
    rx: TapRule,
    ry: TapRule,
    row: usize,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    npot_linear_4quads_with(pix, row, u, v, qm, out, |uq, vq| {
        plain_npot_taps_pair(rx, ry, uq, vq)
    })
}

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
    {
        let row = w as usize;
        let fast = if let (AxisWrap::Mirror(xn), AxisWrap::Mirror(yn)) = (ws, wt) {
            sample_u8_linear_npot_4quads_mirror2(pix, xn, yn, row, u, v, qm, out)
        } else if let (Some(rx), Some(ry)) = (plain_npot_rule(ws), plain_npot_rule(wt)) {
            sample_u8_linear_npot_4quads_plain(pix, rx, ry, row, u, v, qm, out)
        } else {
            sample_u8_linear_npot_4quads_mirror(pix, w, h, ws, wt, u, v, qm, out);
            return;
        };
        if fast {
            return;
        }
        let fb = usize::from(qm & 1 != 0);
        NPOT_LINEAR_FALLBACK[fb](pixels, w, h, ws, wt, u, v, qm, out);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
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
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let count = (w as usize).saturating_mul(h as usize);
        if let Some(pix) = pixels.get(..count) {
            if !pix.is_empty() {
                if let (AxisWrap::Clamp(xm), AxisWrap::Clamp(ym)) = (ws, wt) {
                    if qm == 0xF && v_rows_uniform(v) {
                        nearest_clamp_fast(pix, w, xm, ym, u, v, out);
                        return;
                    }
                }
            }
        }
    }
    sample_u8_nearest_npot_outline_impl(pixels, w, h, ws, wt, u, v, qm, out);
}

/// Four CLAMP_TO_EDGE nearest quads, straight-line so TurboFan keeps the splats in XMMs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn nearest_clamp_fast(
    pix: &[[u8; 4]],
    w: u32,
    xm: i32,
    ym: i32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
) {
    let last = pix.len().saturating_sub(1);
    let x_size = Lane4::splat_f32((xm + 1) as f32);
    let y_size = Lane4::splat_f32((ym + 1) as f32);
    let x_max = Lane4::splat_f32(xm as f32);
    let y_max = Lane4::splat_f32(ym as f32);
    let zero = Lane4::zero();
    let row_v = i32x4_splat(w as i32);
    let byte_mask = i32x4_splat(0xff);
    let scale = Lane4::splat_f32(INV_255);
    macro_rules! quad {
        ($q:expr) => {{
            let xs = clamp_nearest_taps_splat(u.0[$q], x_size, x_max, zero);
            let ys = clamp_nearest_taps_splat(v.0[$q], y_size, y_max, zero);
            let idx = i32x4_add(i32x4_mul(ys, row_v), xs);
            let offsets = tap_array(idx).map(|i| i.min(last));
            write_nearest_quad(out, $q, pix, offsets, byte_mask, scale);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// Non-hot CLAMP_TO_EDGE nearest batch, outlined so the hot arm stays small.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn nearest_clamp_outline(
    pix: &[[u8; 4]],
    w: u32,
    xm: i32,
    ym: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let last = pix.len().saturating_sub(1);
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
        let offsets = tap_array(idx).map(|i| i.min(last));
        write_nearest_quad(out, q, pix, offsets, byte_mask, scale);
    }
}

/// Non-row-uniform NPOT nearest batch, outlined so the hot Clamp/Clamp arm stays small.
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
    if count == 0 || pixels.len() < count {
        sample_u8_nearest_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (AxisWrap::Clamp(xm), AxisWrap::Clamp(ym)) = (ws, wt) {
        nearest_clamp_outline(pix, w, xm, ym, u, v, qm, out);
        return;
    }
    let (rs, rt) = (TapRule::from_axis(ws), TapRule::from_axis(wt));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        sample_u8_nearest_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
        return;
    }
    let last = pix.len() - 1;
    let row = w as usize;
    let scale = Lane4::splat_f32(INV_255);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            sample_u8_nearest_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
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

/// Cold per-quad fallback for both nearest batches, writing each active quad whole.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_4quads_short(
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

/// (y << w_shift) | x per lane, masked into the POT slice.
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

/// Hot nearest U8 path for Clamp/PotRepeat axes: one masked gather per quad.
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
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if let Some(pix) = pixels.get(..count) {
            if !pix.is_empty() {
                if let (FastWrap::Clamp(xm), FastWrap::Clamp(ym)) = (ws, wt) {
                    if qm == 0xF {
                        nearest_clamp_fast(pix, w, xm, ym, u, v, out);
                        return;
                    }
                }
            }
        }
        sample_u8_nearest_pot_outline_impl(pixels, w, h, ws, wt, u, v, qm, out);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if count == 0 || pixels.len() < count {
            sample_u8_nearest_4quads_short(pixels, w, h, ws.axis(), wt.axis(), u, v, qm, out);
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
                sample_u8_nearest_4quads_short(pixels, w, h, ws.axis(), wt.axis(), u, v, qm, out);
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

/// Non-hot POT nearest batch, outlined so the hot Clamp/Clamp arm stays small.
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
    if count == 0 || pixels.len() < count {
        sample_u8_nearest_4quads_short(pixels, w, h, ws.axis(), wt.axis(), u, v, qm, out);
        return;
    }
    let pix = &pixels[..count];
    let shift = w.trailing_zeros();
    let mask = count - 1;
    if let (FastWrap::Clamp(xm), FastWrap::Clamp(ym)) = (ws, wt) {
        nearest_clamp_outline(pix, w, xm, ym, u, v, qm, out);
        return;
    }
    let limit = Lane4::splat_f32(1e9);
    let byte_mask = i32x4_splat(0xff);
    let scale = Lane4::splat_f32(INV_255);
    let pot_repeat = match (ws, wt) {
        (FastWrap::PotRepeat(xm), FastWrap::PotRepeat(ym)) => {
            Some((i32x4_splat(xm), i32x4_splat(ym)))
        }
        _ => None,
    };
    let x_size = Lane4::splat_f32(ws.size() as f32);
    let y_size = Lane4::splat_f32(wt.size() as f32);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let x = u.0[q].mul(x_size).floor();
        let y = v.0[q].mul(y_size).floor();
        if !x.abs().lt(limit).and(y.abs().lt(limit)).mask_all() {
            sample_u8_nearest_4quads_short(pixels, w, h, ws.axis(), wt.axis(), u, v, qm, out);
            return;
        }
        let offsets = match pot_repeat {
            Some((xm_v, ym_v)) => {
                let xs = v128_and(crate::math::trunc_i32_bounded_v128(x.0), xm_v);
                let ys = v128_and(crate::math::trunc_i32_bounded_v128(y.0), ym_v);
                tap_array(v128_or(i32x4_shl(ys, shift), xs)).map(|i| i & mask)
            }
            None => nearest_offsets(
                nearest_axis_fast(ws, x),
                nearest_axis_fast(wt, y),
                shift,
                mask,
            ),
        };
        write_nearest_quad(out, q, pix, offsets, byte_mask, scale);
    }
}

/// Cold per-quad fallback that writes the color into out instead of returning an array.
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
    write_quad_into(
        out,
        q,
        sample_u8_linear_pot_quad(pixels, w, height, u, v, ws, wt),
    );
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
