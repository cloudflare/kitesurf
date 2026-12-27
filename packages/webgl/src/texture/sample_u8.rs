// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_u8(
    bytes: &[u8],
    width: u32,
    height: u32,
    s: f32,
    t: f32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    if width == 0 || height == 0 {
        return [0.0; 4];
    }
    let w = width as usize;
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        FilterMode::Nearest => {
            let xi = nearest_tap(ws, s, width);
            let yi = nearest_tap(wt, t, height);
            let c = texel_lane(bytes, yi * w + xi).to_f32s();
            [
                c[0] * INV_255,
                c[1] * INV_255,
                c[2] * INV_255,
                c[3] * INV_255,
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx) = axis_taps(ws, s, width);
            let (y0, y1, fy) = axis_taps(wt, t, height);
            let r0 = y0 * w;
            let r1 = y1 * w;
            let c00 = texel_lane(bytes, r0 + x0).to_f32s();
            let c10 = texel_lane(bytes, r0 + x1).to_f32s();
            let c01 = texel_lane(bytes, r1 + x0).to_f32s();
            let c11 = texel_lane(bytes, r1 + x1).to_f32s();
            // Blend in unnormalized texel units and scale once, saving three multiplies.
            let mut out = [0.0f32; 4];
            for (i, slot) in out.iter_mut().enumerate() {
                let top = c00[i] + (c10[i] - c00[i]) * fx;
                let bot = c01[i] + (c11[i] - c01[i]) * fx;
                *slot = (top + (bot - top) * fy) * INV_255;
            }
            out
        }
    }
}

/// Reads one RGBA texel as an unnormalized `0..=255` lane, zero when out of bounds.
#[cfg(test)]
#[inline(always)]
pub(super) fn texel_lane(bytes: &[u8], index: usize) -> Lane4 {
    let base = index * 4;
    match bytes.get(base..base + 4) {
        Some(px) => Lane4::from_f32s(px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32),
        None => Lane4::zero(),
    }
}

/// Samples one U8 level for all four lanes, resolving both wrap modes once per quad.
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_u8_quad(
    bytes: &[u8],
    width: u32,
    height: u32,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let w = width as usize;
    if w == 0 || height == 0 {
        return [Lane4::zero(); 4];
    }
    // Every tap index stays below `w * height`; a short buffer takes the zero-filling
    // general path instead of the unchecked POT loads.
    let (pixels, _) = bytes.as_chunks::<4>();
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        // Every linear U8 level runs the same TMU kernel the 16-wide batch uses, so a quad
        // never mixes formulas with its neighbours; POT levels keep the shift/mask gather.
        FilterMode::Linear => {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            match (FastWrap::new(ws), FastWrap::new(wt)) {
                (Some(fs), Some(ft)) if w.is_power_of_two() && height.is_power_of_two() => {
                    sample_u8_linear_pot_quad(pixels, w, height, u, v, fs, ft)
                }
                _ => sample_u8_linear_npot_quad(pixels, w, height, u, v, ws, wt),
            }
        }
        FilterMode::Nearest => sample_u8_nearest_quad(pixels, w, ws, wt, us, vs, width, height),
    }
}

/// `sample_level_u8_quad` writing quad `q` straight into `out`, with no color array in
/// the caller's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_u8_quad_into(
    bytes: &[u8],
    width: u32,
    height: u32,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let w = width as usize;
    if w == 0 || height == 0 {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    let (pixels, _) = bytes.as_chunks::<4>();
    let ws = axis_wrap(width, wrap_s);
    let wt = axis_wrap(height, wrap_t);
    match filter {
        FilterMode::Linear => {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            match (FastWrap::new(ws), FastWrap::new(wt)) {
                (Some(fs), Some(ft)) if w.is_power_of_two() && height.is_power_of_two() => {
                    sample_u8_linear_pot_quad_into(pixels, w, height, u, v, fs, ft, out, q)
                }
                _ => sample_u8_linear_npot_quad_into(pixels, w, height, u, v, ws, wt, out, q),
            }
        }
        FilterMode::Nearest => {
            let color = sample_u8_nearest_quad(pixels, w, ws, wt, *us, *vs, width, height);
            write_quad_into(out, q, color);
        }
    }
}

/// Bilinear blend of one lane's four corner texels, RGBA packed in a single lane.
/// Both lerps stay unfused so the result is bit-identical to the scalar `lerp4` reference.
#[inline(always)]
pub(super) fn blend_rgba(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: f32,
    fy: f32,
) -> Lane4 {
    let fx4 = Lane4::splat_f32(fx);
    let fy4 = Lane4::splat_f32(fy);
    let top = c00.add(c10.sub(c00).mul(fx4));
    let bot = c01.add(c11.sub(c01).mul(fx4));
    top.add(bot.sub(top).mul(fy4))
}

/// `blend_rgba` with the two fractions already broadcast per lane.
#[inline(always)]
pub(super) fn blend_rgba_splat(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> Lane4 {
    let top = c00.add(c10.sub(c00).mul(fx));
    let bot = c01.add(c11.sub(c01).mul(fx));
    top.add(bot.sub(top).mul(fy))
}

/// Broadcasts one lane of a `Lane4` to all four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn splat_lane4(v: Lane4, lane: usize) -> Lane4 {
    match lane & 3 {
        0 => Lane4(i32x4_shuffle::<0, 0, 0, 0>(v.0, v.0)),
        1 => Lane4(i32x4_shuffle::<1, 1, 1, 1>(v.0, v.0)),
        2 => Lane4(i32x4_shuffle::<2, 2, 2, 2>(v.0, v.0)),
        _ => Lane4(i32x4_shuffle::<3, 3, 3, 3>(v.0, v.0)),
    }
}

/// Host replay of [`splat_lane4`].
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn splat_lane4(v: Lane4, lane: usize) -> Lane4 {
    Lane4::splat_f32(v.to_f32s()[lane & 3])
}

/// Bilinear blend of the four corner texels of each lane, scaled to `0.0..=1.0`.
#[inline(always)]
pub(super) fn blend_quad(pixels: &[[u8; 4]], w: usize, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let (x0, x1, fx) = x;
    let (y0, y1, fy) = y;
    let (x0, x1) = (tap_array(x0), tap_array(x1));
    let (y0, y1) = (tap_array(y0), tap_array(y1));
    let (fx, fy) = (fx.to_f32s(), fy.to_f32s());
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| {
        let r0 = y0[l] * w;
        let r1 = y1[l] * w;
        blend_rgba(
            fetch_u8_lane(pixels, r0 + x0[l]),
            fetch_u8_lane(pixels, r0 + x1[l]),
            fetch_u8_lane(pixels, r1 + x0[l]),
            fetch_u8_lane(pixels, r1 + x1[l]),
            fx[l],
            fy[l],
        )
    };
    let px = Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)]);
    core::array::from_fn(|c| px[c].mul(scale))
}

/// Gathers the four masked tap words of one quad into per-pixel vectors.
#[inline(always)]
pub(super) fn masked_taps(
    pixels: &[[u8; 4]],
    w_shift: u32,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    if pixels.is_empty() {
        return ([0; 4], [0; 4], [0; 4], [0; 4]);
    }
    let (x0, x1, _) = x;
    let (y0, y1, _) = y;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Rows and offsets stay in `v128`; each scalar `& mask` proves its gather in bounds,
        // so the four loads fuse into `v128.load32_zero`.
        let mask = pixels.len() - 1;
        let row0 = i32x4_shl(y0, w_shift);
        let row1 = i32x4_shl(y1, w_shift);
        let idx00 = tap_array(v128_or(row0, x0));
        let idx10 = tap_array(v128_or(row0, x1));
        let idx01 = tap_array(v128_or(row1, x0));
        let idx11 = tap_array(v128_or(row1, x1));
        let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
        let (mut p00, mut p10, mut p01, mut p11) = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            p00[l] = texel(idx00[l]);
            p10[l] = texel(idx10[l]);
            p01[l] = texel(idx01[l]);
            p11[l] = texel(idx11[l]);
        }
        (p00, p10, p01, p11)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        // Derive the mask from the slice length so every masked gather is provably in bounds.
        let mask = pixels.len() - 1;
        let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
        let (x0, x1) = (tap_array(x0), tap_array(x1));
        let (y0, y1) = (tap_array(y0), tap_array(y1));
        let mut p00 = [0u32; 4];
        let mut p10 = [0u32; 4];
        let mut p01 = [0u32; 4];
        let mut p11 = [0u32; 4];
        for l in 0..4 {
            let r0 = y0[l] << w_shift;
            let r1 = y1[l] << w_shift;
            p00[l] = texel(r0 | x0[l]);
            p10[l] = texel(r0 | x1[l]);
            p01[l] = texel(r1 | x0[l]);
            p11[l] = texel(r1 | x1[l]);
        }
        (p00, p10, p01, p11)
    }
}

/// `blend_quad` over a POT texel slice: every tap is `(row | x) & (pixels.len() - 1)`.
#[inline(always)]
pub(super) fn blend_quad_masked(
    pixels: &[[u8; 4]],
    w_shift: u32,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = masked_taps(pixels, w_shift, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `blend_quad_masked` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_quad_masked_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    w_shift: u32,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
    let (p00, p10, p01, p11) = masked_taps(pixels, w_shift, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, wx, wy);
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Gathers the four tap words of one quad at `row * w + col`, for the NPOT kernels.
#[inline(always)]
pub(super) fn row_taps(
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    // Callers slice the exact non-empty `w * h` texels, so every tap is inside the level.
    // The empty guard makes `last` a provable bound, so no gather emits a panic site.
    if pixels.is_empty() {
        return ([0; 4], [0; 4], [0; 4], [0; 4]);
    }
    let last = pixels.len() - 1;
    let texel = |index: usize| u32::from_le_bytes(pixels[index.min(last)]);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (idx00, idx10, idx01, idx11) = {
        // Rows and offsets stay in `v128`, mirroring `masked_taps`: two multiplies and two
        // adds replace 16 scalar `y * w` products per quad.
        let ws = i32x4_splat(w as i32);
        let row0 = i32x4_mul(y.0, ws);
        let row1 = i32x4_mul(y.1, ws);
        (
            i32x4_add(row0, x.0),
            i32x4_add(row0, x.1),
            i32x4_add(row1, x.0),
            i32x4_add(row1, x.1),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (idx00, idx10, idx01, idx11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let mk = |xs: [usize; 4], ys: [usize; 4]| {
            tap4_from_array(core::array::from_fn(|l| ys[l] * w + xs[l]))
        };
        (mk(x0, y0), mk(x1, y0), mk(x0, y1), mk(x1, y1))
    };
    let (mut p00, mut p10, mut p01, mut p11) = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
    macro_rules! lane {
        ($l:literal) => {{
            p00[$l] = texel(tap_lane::<$l>(idx00));
            p10[$l] = texel(tap_lane::<$l>(idx10));
            p01[$l] = texel(tap_lane::<$l>(idx01));
            p11[$l] = texel(tap_lane::<$l>(idx11));
        }};
    }
    lane!(0);
    lane!(1);
    lane!(2);
    lane!(3);
    (p00, p10, p01, p11)
}

/// `blend_quad` on the fixed-point TMU kernel, over row-major (NPOT) taps.
#[inline(always)]
pub(super) fn blend_quad_npot(
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = row_taps(pixels, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `blend_quad_npot` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_quad_npot_into(
    out: &mut [Lane16; 4],
    q: usize,
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = row_taps(pixels, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Fixed-point bilinear weights in `0..=256`, one per lane, in the target's vector form.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type Weight4 = v128;
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) type Weight4 = [i32; 4];

/// Rounds four bilinear fractions to the `0..=256` fixed-point weights of the TMU formula.
/// `f` is a `QuadAxis` fraction in `[0, 1]`, so `f * 256 + 0.5` is in `0.5..=256.5` and the
/// bounded trunc is exact; the scalar fallback saturates the cast identically for any input.
#[inline(always)]
pub(super) fn fixed_weights4(f: Lane4) -> Weight4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let scaled = f.mul_add(Lane4::splat_f32(256.0), Lane4::splat_f32(0.5));
        crate::math::trunc_i32_bounded_v128(scaled.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut out = [0i32; 4];
        for (bits, slot) in f.0.iter().zip(out.iter_mut()) {
            *slot = (f32::from_bits(*bits) * 256.0 + 0.5) as i32;
        }
        out
    }
}

/// Hardware-TMU bilinear blend of four RGBA8 pixels, two at a time, from vector corner words.
/// `wx1`/`wy1` are `0..=256` fixed-point weights per lane, so `wx0 = 256 - wx1`. Both
/// lerps are exact integers below `255 * 65536 < 2^24`, so the `f32` result is exact.
/// Returns channel-major integer lanes before the caller's `INV_255_65536` scale.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn bilerp_rgba8_quad_v(
    c00: v128,
    c10: v128,
    c01: v128,
    c11: v128,
    wx1: Weight4,
    wy1: Weight4,
) -> [v128; 4] {
    // Duplicate each 16-bit weight into both halves, then broadcast 32-bit pairs; this
    // replaces two byte-shuffle masks (each materialized from immediates) with one
    // shift/or and two lane shuffles.
    let wdup = v128_or(wx1, i32x4_shl(wx1, 16));
    let wx01 = i32x4_shuffle::<0, 0, 1, 1>(wdup, wdup);
    // `a*256 + (b-a)*w` wraps to the exact `a*(256-w) + b*w` in `u16`/`i32`, so no 256
    // splat is materialized inside the loop.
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
    // The vertical pass takes the low and high `u16` halves as `u32` lane pairs, so one
    // weight vector serves two channels and the lane shuffle lands channel-major.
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
    [
        i32x4_shuffle::<0, 2, 4, 6>(r01_lo, r23_lo),
        i32x4_shuffle::<0, 2, 4, 6>(r01_hi, r23_hi),
        i32x4_shuffle::<1, 3, 5, 7>(r01_lo, r23_lo),
        i32x4_shuffle::<1, 3, 5, 7>(r01_hi, r23_hi),
    ]
}

/// Hardware-TMU bilinear blend of four RGBA8 pixels from array corner words.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn bilerp_rgba8_quad_i32(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [v128; 4] {
    let c00 = u32x4(p00[0], p00[1], p00[2], p00[3]);
    let c10 = u32x4(p10[0], p10[1], p10[2], p10[3]);
    let c01 = u32x4(p01[0], p01[1], p01[2], p01[3]);
    let c11 = u32x4(p11[0], p11[1], p11[2], p11[3]);
    bilerp_rgba8_quad_v(c00, c10, c01, c11, wx1, wy1)
}

/// Float view of [`bilerp_rgba8_quad_i32`]; every channel is exact below `2^24`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn bilerp_rgba8_quad(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [Lane4; 4] {
    let ch = bilerp_rgba8_quad_i32(p00, p10, p01, p11, wx1, wy1);
    [
        Lane4(f32x4_convert_i32x4(ch[0])),
        Lane4(f32x4_convert_i32x4(ch[1])),
        Lane4(f32x4_convert_i32x4(ch[2])),
        Lane4(f32x4_convert_i32x4(ch[3])),
    ]
}

/// Rounds one fixed-point bilerp channel to its 8-bit code, matching the float pack
/// bit for bit: `(i + 32768) >> 16`, plus the float rounding tie at remainder `0xffff`
/// for quotients `>= 129`, where `i * INV_255_65536 * 255 + 0.5` rounds up. `i` is in
/// `0..=0xff0000`, so the signed shift and compare equal the logical ones and stay 1 op.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn round_bilerp_channel_v128(i: v128, bias: v128, big_limit: v128) -> v128 {
    let t = i32x4_add(i, bias);
    let q = i32x4_shr(t, 16);
    let tie = i32x4_eq(v128_and(t, i32x4_splat(0xffff)), i32x4_splat(0xffff));
    let big = i32x4_gt(q, big_limit);
    i32x4_sub(q, v128_and(tie, big))
}

/// Packs four channel-major bilerp quads to one interleaved RGBA8 vector, then ORs the
/// alpha byte mask into every pixel. Rounded channels are already `0..=255`, so shifts and
/// ORs interleave them without saturation narrows or a shuffle mask.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_bilerp_quad_i32(ch: [v128; 4], alpha_mask: v128) -> v128 {
    let bias = i32x4_splat(32768);
    let big_limit = i32x4_shr(bias, 8);
    let r = round_bilerp_channel_v128(ch[0], bias, big_limit);
    let g = round_bilerp_channel_v128(ch[1], bias, big_limit);
    let b = round_bilerp_channel_v128(ch[2], bias, big_limit);
    let a = round_bilerp_channel_v128(ch[3], bias, big_limit);
    let rg = v128_or(r, i32x4_shl(g, 8));
    let ba = v128_or(i32x4_shl(b, 16), i32x4_shl(a, 24));
    v128_or(v128_or(rg, ba), alpha_mask)
}

/// Host replay of [`bilerp_rgba8_quad`]: the same integer arithmetic, lane by lane.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn bilerp_rgba8_quad(
    p00: [u32; 4],
    p10: [u32; 4],
    p01: [u32; 4],
    p11: [u32; 4],
    wx1: Weight4,
    wy1: Weight4,
) -> [Lane4; 4] {
    let pixel = |l: usize| {
        let (wx1, wy1) = (wx1[l] as u32, wy1[l] as u32);
        let (wx0, wy0) = (256 - wx1, 256 - wy1);
        let channel = |shift: u32| {
            let texel = |p: u32| (p >> shift) & 0xff;
            let top = texel(p00[l]) * wx0 + texel(p10[l]) * wx1;
            let bot = texel(p01[l]) * wx0 + texel(p11[l]) * wx1;
            (top * wy0 + bot * wy1) as f32
        };
        Lane4::from_f32s(channel(0), channel(8), channel(16), channel(24))
    };
    Lane4::transpose4([pixel(0), pixel(1), pixel(2), pixel(3)])
}

/// Host replay of [`round_bilerp_channel_v128`]: the same integer rounding rule.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn round_bilerp_channel_i32(i: i32) -> u8 {
    let t = i + 32768;
    let mut q = t >> 16;
    if (t & 0xffff) == 0xffff && q >= 129 {
        q += 1;
    }
    q as u8
}

/// Scalar reference for the quad kernel; tests compare the two bit for bit.
#[cfg(test)]
#[inline(always)]
pub(super) fn bilerp_rgba8_lane(
    p00: u32,
    p10: u32,
    p01: u32,
    p11: u32,
    wx1: i16,
    wy1: i16,
) -> Lane4 {
    let (wx0, wx1) = ((256 - wx1) as u32, wx1 as u32);
    let (wy0, wy1) = ((256 - wy1) as u32, wy1 as u32);
    let channel = |shift: u32| {
        let texel = |p: u32| (p >> shift) & 0xff;
        let top = texel(p00) * wx0 + texel(p10) * wx1;
        let bot = texel(p01) * wx0 + texel(p11) * wx1;
        (top * wy0 + bot * wy1) as f32
    };
    Lane4::from_f32s(channel(0), channel(8), channel(16), channel(24))
}

/// One POT RGBA8 level's pixels, dimensions, and resolved fast wraps.
#[derive(Clone, Copy)]
pub(super) struct PotLevel<'a> {
    pub(super) pixels: &'a [[u8; 4]],
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) ws: FastWrap,
    pub(super) wt: FastWrap,
}

impl PotLevel<'_> {
    /// One quad's linear color from this level, on the leaf kernel the 4-quad batch uses.
    #[inline(always)]
    pub(super) fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_linear_pot_quad(self.pixels, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    /// `linear` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        sample_u8_linear_pot_quad_into(
            self.pixels,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    /// One quad's nearest color, on the exact-wrap kernel the single-quad path uses.
    #[inline(always)]
    pub(super) fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_nearest_quad(
            self.pixels,
            self.w as usize,
            self.ws.axis(),
            self.wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match filter {
            FilterMode::Linear => self.linear(u, v),
            FilterMode::Nearest => self.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn color_into(
        &self,
        filter: FilterMode,
        u: Lane4,
        v: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        match filter {
            FilterMode::Linear => self.linear_into(u, v, out, q),
            FilterMode::Nearest => write_quad_into(out, q, self.nearest(u, v)),
        }
    }
}

/// One level's POT RGBA8 pixels with the fast-wrap taps both kernels need.
#[inline(always)]
pub(super) fn pot_u8_linear<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<PotLevel<'a>> {
    let (w, h) = (level.width, level.height);
    if !w.is_power_of_two() || !h.is_power_of_two() || level.format.is_u8_integer() {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let ws = fast_wrap(w, state.wrap_s)?;
    let wt = fast_wrap(h, state.wrap_t)?;
    Some(PotLevel {
        pixels: bytes.as_chunks::<4>().0,
        w,
        h,
        ws,
        wt,
    })
}

/// One non-power-of-two RGBA8 level's pixels with the wrap rules the NPOT kernels need.
#[derive(Clone, Copy)]
pub(super) struct NpotLevel<'a> {
    pub(super) pixels: &'a [[u8; 4]],
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) ws: AxisWrap,
    pub(super) wt: AxisWrap,
}

impl NpotLevel<'_> {
    /// One quad's linear color from this level, on the leaf kernel the 4-quad batch uses.
    #[inline(always)]
    pub(super) fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_linear_npot_quad(self.pixels, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    /// `linear` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        sample_u8_linear_npot_quad_into(
            self.pixels,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    /// One quad's nearest color, on the exact-wrap kernel the single-quad path uses.
    #[inline(always)]
    pub(super) fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        sample_u8_nearest_quad(
            self.pixels,
            self.w as usize,
            self.ws,
            self.wt,
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match filter {
            FilterMode::Linear => self.linear(u, v),
            FilterMode::Nearest => self.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn color_into(
        &self,
        filter: FilterMode,
        u: Lane4,
        v: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        match filter {
            FilterMode::Linear => self.linear_into(u, v, out, q),
            FilterMode::Nearest => write_quad_into(out, q, self.nearest(u, v)),
        }
    }
}

/// One non-POT level's RGBA8 pixels with the wrap rules both NPOT kernels need.
#[inline(always)]
pub(super) fn npot_u8_linear<'a>(
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<NpotLevel<'a>> {
    let (w, h) = (level.width, level.height);
    if w == 0
        || h == 0
        || (w.is_power_of_two() && h.is_power_of_two())
        || level.format.is_u8_integer()
    {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let pixels = bytes.as_chunks::<4>().0;
    if pixels.len() < (w as usize).saturating_mul(h as usize) {
        return None;
    }
    Some(NpotLevel {
        pixels,
        w,
        h,
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}
