// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// `2^112` scales the rebiased half bits into f32: normals, subnormals and signed zero all
/// decode exactly, while Inf/NaN halves become finite and are caught by the max-bits check.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const F16_DECODE_SCALE: f32 = f32::from_bits(0x7780_0000);

/// Decodes one RGBA16F texel and folds its absolute half bits into `max_bits`, so callers
/// check Inf/NaN once per batch or bail out early. Finite halves, subnormals and signed zero
/// match the scalar `f16_to_f32` bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_plain_texel(h: [u16; 4], max_bits: v128) -> (Lane4, v128) {
    let raw = i64x2(
        (u64::from(h[0])
            | (u64::from(h[1]) << 16)
            | (u64::from(h[2]) << 32)
            | (u64::from(h[3]) << 48)) as i64,
        0,
    );
    let raw32 = u32x4_extend_low_u16x8(raw);
    let abs32 = v128_and(raw32, i32x4_splat(0x7fff));
    let max_bits = i32x4_max(max_bits, abs32);
    let mag = i32x4_shl(abs32, 13);
    let sign = i32x4_shl(v128_xor(raw32, abs32), 16);
    let value = Lane4(v128_or(sign, mag)).mul(Lane4::splat_f32(F16_DECODE_SCALE));
    (value, max_bits)
}

/// Reads and decodes one RGBA16F texel from a full pixel slice, clamped to `last`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_plain_texel_at(
    pixels: &[[u16; 4]],
    index: usize,
    last: usize,
    max_bits: v128,
) -> (Lane4, v128) {
    f16_plain_texel(pixels[index.min(last)], max_bits)
}

/// Reads and decodes one RGBA16F texel from a pre-sliced row, clamped to the row's own last
/// index so LLVM proves the load in bounds without a panic path.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16_row_texel(row: &[[u16; 4]], index: usize, max_bits: v128) -> (Lane4, v128) {
    let Some(last) = row.len().checked_sub(1) else {
        return (Lane4::zero(), max_bits);
    };
    f16_plain_texel(row[index.min(last)], max_bits)
}

/// True when `max_bits` holds no half exponent of all ones (Inf or NaN).
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_max_finite(max_bits: v128) -> bool {
    i8x16_bitmask(i32x4_ge(max_bits, i32x4_splat(0x7c00))) == 0
}

/// True when any lane of `max_bits` holds a half Inf/NaN exponent: absolute half bits at
/// least `0x7c00` have all of the `0x7c00` mask bits set.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_has_special(max_bits: v128) -> bool {
    let masked = v128_and(max_bits, i32x4_splat(0x7c00));
    Lane4(i32x4_eq(masked, i32x4_splat(0x7c00))).mask_any()
}

/// One Rgba16F level's pixels with the taps and gather its 4-quad kernel needs.
#[derive(Clone, Copy)]
pub(super) struct F16Level<'a> {
    pub(super) pixels: &'a [[u16; 4]],
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) pot: bool,
    pub(super) y_flipped: bool,
    pub(super) ws: AxisWrap,
    pub(super) wt: AxisWrap,
}

/// One Rgba16F level's pixels with the tap rules, or `None` for other storage or empty levels.
#[inline(always)]
pub(super) fn f16_level<'a>(level: &'a MipLevel, state: &SamplerState) -> Option<F16Level<'a>> {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || !level.format.stores_f16() || level.is_srgb() {
        return None;
    }
    let TexelData::F16(data) = &level.data else {
        return None;
    };
    let pixels = data.as_chunks::<4>().0;
    if pixels.len() < (w as usize).saturating_mul(h as usize) {
        return None;
    }
    Some(F16Level {
        pixels,
        w,
        h,
        pot: w.is_power_of_two() && h.is_power_of_two(),
        y_flipped: level.y_flipped(),
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}

/// Reads one RGBA16F texel at an index inside the level, zero when the slice is shorter.
#[inline(always)]
pub(super) fn f16_lane_at(pixels: &[[u16; 4]], index: usize, last: usize) -> Lane4 {
    // Valid taps are already inside `0..=last`; the clamp keeps the lookup on the fast path.
    match pixels.get(index.min(last)) {
        Some(px) => f16_to_f32_x4(*px),
        None => Lane4::zero(),
    }
}

/// Single-level clamp depth quad for the 4-lane sampler; `None` for other storage or a
/// short/empty payload. Taps and lerp match `sample_depth_*_clamp_4quads` bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn sample_depth_clamp_quad_4(
    level: &MipLevel,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
) -> Option<[Lane4; 4]> {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return None;
    }
    let TexelData::Depth(data) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return None;
    }
    let depth = &data[..count];
    let last = count - 1;
    let w_row = row_width(w as usize);
    let (w_max, h_max) = ((w - 1) as i32, (h - 1) as i32);
    let one = Lane4::splat_f32(1.0);
    let color = match filter {
        FilterMode::Nearest => {
            let xs = clamp_nearest_taps(u, w_max);
            let ys = clamp_nearest_taps(v, h_max);
            let value = depth_gather(depth, row_offset_taps_w(xs, ys, w_row), last);
            [value, value, value, one]
        }
        FilterMode::Linear => {
            let x = clamp_linear_taps(u, w_max);
            let y = clamp_linear_taps(v, h_max);
            let d00 = depth_gather(depth, row_offset_taps_w(x.0, y.0, w_row), last);
            let d10 = depth_gather(depth, row_offset_taps_w(x.1, y.0, w_row), last);
            let top = d00.add(d10.sub(d00).mul(x.2));
            let d01 = depth_gather(depth, row_offset_taps_w(x.0, y.1, w_row), last);
            let d11 = depth_gather(depth, row_offset_taps_w(x.1, y.1, w_row), last);
            let bot = d01.add(d11.sub(d01).mul(x.2));
            let value = top.add(bot.sub(top).mul(y.2));
            // The scalar reference lerps the constant alpha, so a NaN fraction stays NaN.
            let alpha = one.add(one.sub(one).mul(x.2));
            let alpha = alpha.add(alpha.sub(alpha).mul(y.2));
            [value, value, value, alpha]
        }
    };
    Some(color)
}

/// Single-level RGBA16F quad for the 4-lane sampler: plain POT wraps take the finite SIMD
/// decode, `None` for other wraps, non-F16 storage or an Inf/NaN texel.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn sample_f16_single_level_quad(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
) -> Option<[Lane4; 4]> {
    let f16 = f16_level(level, state)?;
    let v = if f16.y_flipped {
        Lane4::splat_f32(1.0).sub(v)
    } else {
        v
    };
    let w = f16.w as usize;
    let count = w.saturating_mul(f16.h as usize);
    if count == 0 || f16.pixels.len() < count {
        return None;
    }
    let pixels = &f16.pixels[..count];
    let last = count - 1;
    let w_row = row_width(w);
    match filter {
        FilterMode::Linear => {
            let (xr, xb) = plain_axis_wrap(f16.ws)?;
            let (yr, yb) = plain_axis_wrap(f16.wt)?;
            let x = f16_plain_axis_taps(u, xb, xr)?;
            let y = f16_plain_axis_taps(v, yb, yr)?;
            let (p00, p10) = (
                row_offset_taps_w(x.0, y.0, w_row),
                row_offset_taps_w(x.1, y.0, w_row),
            );
            let (p01, p11) = (
                row_offset_taps_w(x.0, y.1, w_row),
                row_offset_taps_w(x.1, y.1, w_row),
            );
            let (quad, acc) =
                f16_linear_quad_acc(pixels, p00, p10, p01, p11, x.2, y.2, last, i32x4_splat(0));
            if f16_max_finite(acc) {
                Some(quad)
            } else {
                None
            }
        }
        FilterMode::Nearest => {
            let rs = TapRule::from_axis(f16.ws);
            let rt = TapRule::from_axis(f16.wt);
            let xs = nearest_rule_4(rs, u)?;
            let ys = nearest_rule_4(rt, v)?;
            let idx = f16_offsets(f16.pot, xs, ys, f16.w.trailing_zeros(), w, last);
            Some(f16_nearest_quad(pixels, idx, last))
        }
    }
}

/// Decodes and bilerps one linear RGBA16F quad, folding each texel's absolute half bits
/// into `max_bits` and stopping early when a lane holds an Inf or NaN half.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn f16_linear_quad_acc(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    max_bits: v128,
) -> ([Lane4; 4], v128) {
    let mut acc = max_bits;
    let (a, b, c, d) = (
        tap_array(p00),
        tap_array(p10),
        tap_array(p01),
        tap_array(p11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let (c00, a1) = f16_plain_texel_at(pixels, a[l], last, acc);
        let (c10, a2) = f16_plain_texel_at(pixels, b[l], last, a1);
        let fx_l = Lane4::splat_f32(fxs[l]);
        let top = c00.add(c10.sub(c00).mul(fx_l));
        let (c01, a3) = f16_plain_texel_at(pixels, c[l], last, a2);
        let (c11, a4) = f16_plain_texel_at(pixels, d[l], last, a3);
        acc = a4;
        if f16_has_special(acc) {
            break;
        }
        let bot = c01.add(c11.sub(c01).mul(fx_l));
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    (Lane4::transpose4(lanes), acc)
}

/// Writes one linear RGBA16F quad into `out[q]` on the plain fast path, threading each
/// texel's absolute half bits through `max_bits` so the caller checks it once per batch.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_quad_acc(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    acc: v128,
    out: &mut [Lane16; 4],
    q: usize,
) -> v128 {
    let (quad, acc) = f16_linear_quad_acc(pixels, p00, p10, p01, p11, fx, fy, last, acc);
    write_quad_into(out, q, quad);
    acc
}

/// Writes one linear RGBA16F quad into `out[q]` on the plain fast path; false when a
/// sampled texel is Inf or NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_quad(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if last >= pixels.len() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return true;
    }
    let acc = sample_f16_linear_plain_quad_acc(
        pixels,
        p00,
        p10,
        p01,
        p11,
        fx,
        fy,
        last,
        i32x4_splat(0),
        out,
        q,
    );
    f16_max_finite(acc)
}

/// Texel offsets of one RGBA16F quad, kept in the target's tap vector form.
#[inline(always)]
pub(super) fn f16_offsets(
    pot: bool,
    xs: Tap4,
    ys: Tap4,
    shift: u32,
    w: usize,
    last: usize,
) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if pot {
            v128_and(v128_or(i32x4_shl(ys, shift), xs), i32x4_splat(last as i32))
        } else {
            i32x4_add(i32x4_mul(ys, i32x4_splat(w as i32)), xs)
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if pot {
            nearest_offsets(xs, ys, shift, last)
        } else {
            core::array::from_fn(|l| ys[l] * w + xs[l])
        }
    }
}

/// Cold nearest RGBA16F quad decode for batches containing an Inf or NaN texel.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
pub(super) fn f16_nearest_quad_slow(pixels: &[[u16; 4]], idx: Tap4, last: usize) -> [Lane4; 4] {
    Lane4::transpose4([
        f16_lane_at(pixels, tap_lane::<0>(idx), last),
        f16_lane_at(pixels, tap_lane::<1>(idx), last),
        f16_lane_at(pixels, tap_lane::<2>(idx), last),
        f16_lane_at(pixels, tap_lane::<3>(idx), last),
    ])
}

/// Transposed nearest RGBA16F quad from tap offsets, decoding all four texels branchlessly
/// and falling back to the cold decoder only when a sampled texel is Inf or NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_nearest_quad(pixels: &[[u16; 4]], idx: Tap4, last: usize) -> [Lane4; 4] {
    let (l0, a1) = f16_finite_texel_at(pixels, tap_lane::<0>(idx), last, i32x4_splat(0));
    let (l1, a2) = f16_finite_texel_at(pixels, tap_lane::<1>(idx), last, a1);
    let (l2, a3) = f16_finite_texel_at(pixels, tap_lane::<2>(idx), last, a2);
    let (l3, a4) = f16_finite_texel_at(pixels, tap_lane::<3>(idx), last, a3);
    if i8x16_bitmask(a4) != 0 {
        return f16_nearest_quad_slow(pixels, idx, last);
    }
    Lane4::transpose4([l0, l1, l2, l3])
}

/// Writes one nearest RGBA16F quad transposed into `out`, from tap offsets in vector form.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_nearest_quad_into(
    pixels: &[[u16; 4]],
    idx: Tap4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if last >= pixels.len() {
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let quad = f16_nearest_quad(pixels, idx, last);
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let quad = Lane4::transpose4([
        f16_lane_at(pixels, tap_lane::<0>(idx), last),
        f16_lane_at(pixels, tap_lane::<1>(idx), last),
        f16_lane_at(pixels, tap_lane::<2>(idx), last),
        f16_lane_at(pixels, tap_lane::<3>(idx), last),
    ]);
    out[0].0[q] = quad[0];
    out[1].0[q] = quad[1];
    out[2].0[q] = quad[2];
    out[3].0[q] = quad[3];
}

/// One RGBA16F linear lane: decode four corner texels and bilerp them in `Lane4`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_lane(
    pixels: &[[u16; 4]],
    p00: usize,
    p10: usize,
    p01: usize,
    p11: usize,
    fx: f32,
    fy: f32,
    last: usize,
) -> Lane4 {
    if last >= pixels.len() {
        return Lane4::zero();
    }
    let texel = |index: usize| f16_lane_at(pixels, index, last);
    let c00 = texel(p00);
    let c10 = texel(p10);
    let top = c00.add(c10.sub(c00).mul(Lane4::splat_f32(fx)));
    let c01 = texel(p01);
    let c11 = texel(p11);
    let bot = c01.add(c11.sub(c01).mul(Lane4::splat_f32(fx)));
    top.add(bot.sub(top).mul(Lane4::splat_f32(fy)))
}

/// Writes one linear RGBA16F quad transposed into `out`, from tap offsets in vector form.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_quad_lanes(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (a, b, c, d) = (
        tap_array(p00),
        tap_array(p10),
        tap_array(p01),
        tap_array(p11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        lanes[l] = sample_f16_linear_lane(pixels, a[l], b[l], c[l], d[l], fxs[l], fys[l], last);
    }
    let quad = Lane4::transpose4(lanes);
    out[0].0[q] = quad[0];
    out[1].0[q] = quad[1];
    out[2].0[q] = quad[2];
    out[3].0[q] = quad[3];
}

/// Outlined wrapper around [`sample_f16_linear_quad_lanes`] for the general level path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_quad_into(
    pixels: &[[u16; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
    out: &mut [Lane16; 4],
    q: usize,
) {
    sample_f16_linear_quad_lanes(pixels, p00, p10, p01, p11, fx, fy, last, out, q);
}

/// Bilinear taps for one plain POT repeat or clamp axis, using separate multiply and
/// subtract so the fractions match scalar `wrap_coord` bit for bit. Clamp is infallible.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn f16_plain_axis_taps(c: Lane4, bound: i32, repeat: bool) -> Option<QuadAxis> {
    if repeat {
        let x = c
            .mul(Lane4::splat_f32((bound + 1) as f32))
            .sub(Lane4::splat_f32(0.5));
        let fl = x.floor();
        if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
            return None;
        }
        let (t0, t1) = pot_axis_plain_bound(fl, bound, true);
        Some((t0, t1, x.sub(fl)))
    } else {
        Some(clamp_linear_taps(c, bound))
    }
}

/// Bilinear taps for a plain POT repeat/clamp pair with the wrap kinds chosen at runtime.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn fast_taps_plain_pair(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    Some((
        f16_plain_axis_taps(u, x_bound, x_repeat)?,
        f16_plain_axis_taps(v, y_bound, y_repeat)?,
    ))
}

/// Row-hoisted plain Rgba16F batch for constant-V strips: resolves the V taps once and
/// reuses decoded columns when adjacent pixels share a texel column.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_rows_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    _qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    // A checked last index proves `last < pixels.len()` for every gather below.
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let Some((y0, y1, fy)) = f16_plain_axis_taps(v.0[0], y_bound, y_repeat) else {
        return false;
    };
    let max_x = (x_bound.max(0) as usize).min(last);
    let row_len = max_x + 1;
    let max_row = last - max_x;
    let r0t = (tap_lane::<0>(y0) * w).min(max_row);
    let r1t = (tap_lane::<0>(y1) * w).min(max_row);
    let r0b = (tap_lane::<2>(y0) * w).min(max_row);
    let r1b = (tap_lane::<2>(y1) * w).min(max_row);
    let rows_same = r0t == r0b && r1t == r1b;
    let mid_same = r1t == r0b;
    let (Some(row0t), Some(row1t)) = (
        pixels.get(r0t..r0t + row_len),
        pixels.get(r1t..r1t + row_len),
    ) else {
        return false;
    };
    let row0b = if rows_same {
        row0t
    } else if mid_same {
        row1t
    } else {
        let Some(row) = pixels.get(r0b..r0b + row_len) else {
            return false;
        };
        row
    };
    let row1b = if rows_same {
        row1t
    } else {
        let Some(row) = pixels.get(r1b..r1b + row_len) else {
            return false;
        };
        row
    };
    let (fy_top, fy_bot) = (splat_lane4(fy, 0), splat_lane4(fy, 2));
    let mut cached_x = usize::MAX;
    let mut cache = [Lane4::zero(); 4];
    let mut max_bits = i32x4_splat(0);
    macro_rules! decode_col {
        ($cx:expr) => {{
            let cx = $cx;
            let (c0, a1) = f16_row_texel(row0t, cx, max_bits);
            let (c1, a2) = f16_row_texel(row1t, cx, a1);
            let (c2, c3, a3) = if rows_same {
                (c0, c1, a2)
            } else if mid_same {
                let (c3, a3) = f16_row_texel(row1b, cx, a2);
                (c1, c3, a3)
            } else {
                let (c2, a3) = f16_row_texel(row0b, cx, a2);
                let (c3, a4) = f16_row_texel(row1b, cx, a3);
                (c2, c3, a4)
            };
            max_bits = a3;
            [c0, c1, c2, c3]
        }};
    }
    macro_rules! col_at {
        ($cx:expr) => {{
            let cx = $cx;
            if cx != cached_x {
                cache = decode_col!(cx);
                cached_x = cx;
            }
            cache
        }};
    }
    for q in 0..4 {
        let Some((x0, x1, fx)) = f16_plain_axis_taps(u.0[q], x_bound, x_repeat) else {
            return false;
        };
        if !x_pairs_uniform(x0, x1) {
            return false;
        }
        let xas = [tap_lane::<0>(x0), tap_lane::<1>(x0)];
        let xbs = [tap_lane::<0>(x1), tap_lane::<1>(x1)];
        let mut lanes = [Lane4::zero(); 4];
        for px in 0..2 {
            let a = col_at!(xas[px]);
            let b = col_at!(xbs[px]);
            lanes[px] = blend_rgba_splat(a[0], b[0], a[1], b[1], splat_lane4(fx, px), fy_top);
            lanes[px + 2] =
                blend_rgba_splat(a[2], b[2], a[3], b[3], splat_lane4(fx, px + 2), fy_bot);
        }
        write_quad_into(out, q, Lane4::transpose4(lanes));
    }
    f16_max_finite(max_bits)
}

/// Row-hoisted plain Rgba16F batch for strips whose active quads each have one constant V:
/// resolves each row once, skips inactive quads, and keeps the lane loop rolled with no
/// column-cache branches.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_const_v_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    // A checked last index proves `last < pixels.len()` for every gather below.
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let max_x = (x_bound.max(0) as usize).min(last);
    let row_len = max_x + 1;
    let max_row = last - max_x;
    let mut max_bits = i32x4_splat(0);
    let mut row0: &[[u16; 4]] = &pixels[..0];
    let mut row1 = row0;
    let mut same_row = false;
    let mut fy_splat = Lane4::zero();
    let mut prev_v_bits = 0i32;
    let mut have_row = false;
    let uniform_v = v_all_equal(v);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let vq = v.0[q];
        let v_bits = i32x4_extract_lane::<0>(vq.0);
        if !have_row || (!uniform_v && v_bits != prev_v_bits) {
            let Some((y0, y1, fy)) = f16_plain_axis_taps(vq, y_bound, y_repeat) else {
                return false;
            };
            let r0 = (tap_lane::<0>(y0) * w).min(max_row);
            let r1 = (tap_lane::<0>(y1) * w).min(max_row);
            let (Some(next0), Some(next1)) =
                (pixels.get(r0..r0 + row_len), pixels.get(r1..r1 + row_len))
            else {
                return false;
            };
            row0 = next0;
            row1 = next1;
            same_row = r0 == r1;
            fy_splat = splat_lane4(fy, 0);
            prev_v_bits = v_bits;
            have_row = true;
        }
        let Some((x0, x1, fx)) = f16_plain_axis_taps(u.0[q], x_bound, x_repeat) else {
            return false;
        };
        let (xa, xb) = (tap_array(x0), tap_array(x1));
        let fxs = fx.to_f32s();
        let same_col = Lane4(i32x4_eq(x0, x1)).mask_all();
        let mut lanes = [Lane4::zero(); 4];
        if same_row {
            if same_col {
                for l in 0..4 {
                    let (c, a1) = f16_row_texel(row0, xa[l], max_bits);
                    max_bits = a1;
                    let fx_l = Lane4::splat_f32(fxs[l]);
                    let top = c.add(c.sub(c).mul(fx_l));
                    lanes[l] = top.add(top.sub(top).mul(fy_splat));
                }
            } else {
                for l in 0..4 {
                    let (c00, a1) = f16_row_texel(row0, xa[l], max_bits);
                    let (c10, a2) = f16_row_texel(row0, xb[l], a1);
                    max_bits = a2;
                    let fx_l = Lane4::splat_f32(fxs[l]);
                    let top = c00.add(c10.sub(c00).mul(fx_l));
                    lanes[l] = top.add(top.sub(top).mul(fy_splat));
                }
            }
        } else if same_col {
            for l in 0..4 {
                let (c00, a1) = f16_row_texel(row0, xa[l], max_bits);
                let (c01, a2) = f16_row_texel(row1, xa[l], a1);
                max_bits = a2;
                let fx_l = Lane4::splat_f32(fxs[l]);
                let top = c00.add(c00.sub(c00).mul(fx_l));
                let bot = c01.add(c01.sub(c01).mul(fx_l));
                lanes[l] = top.add(bot.sub(top).mul(fy_splat));
            }
        } else {
            for l in 0..4 {
                let (c00, a1) = f16_row_texel(row0, xa[l], max_bits);
                let (c10, a2) = f16_row_texel(row0, xb[l], a1);
                let fx_l = Lane4::splat_f32(fxs[l]);
                let top = c00.add(c10.sub(c00).mul(fx_l));
                let (c01, a3) = f16_row_texel(row1, xa[l], a2);
                let (c11, a4) = f16_row_texel(row1, xb[l], a3);
                max_bits = a4;
                let bot = c01.add(c11.sub(c01).mul(fx_l));
                lanes[l] = top.add(bot.sub(top).mul(fy_splat));
                if f16_has_special(max_bits) {
                    return false;
                }
            }
        }
        write_quad_into(out, q, Lane4::transpose4(lanes));
    }
    f16_max_finite(max_bits)
}

/// Linear Rgba16F plain POT batch without the shared-row shortcut; false when a sampled
/// texel is infinity or NaN, or a repeat coordinate is past the exact tap range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_general_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    // A checked last index proves `last < pixels.len()`, so the tap gathers clamp into
    // the slice without a bounds check or a panic path.
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let wv = i32x4_splat(w as i32);
    let mut acc = i32x4_splat(0);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            fast_taps_plain_pair(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
        else {
            return false;
        };
        let (row0, row1) = (i32x4_mul(y.0, wv), i32x4_mul(y.1, wv));
        let (p00, p10) = (i32x4_add(row0, x.0), i32x4_add(row0, x.1));
        let (p01, p11) = (i32x4_add(row1, x.0), i32x4_add(row1, x.1));
        acc = sample_f16_linear_plain_quad_acc(
            pixels, p00, p10, p01, p11, x.2, y.2, last, acc, out, q,
        );
    }
    f16_max_finite(acc)
}

/// Runtime-indexed table so `wasm-opt -O3` keeps the row-hoisted kernels out of the plain
/// batch frame instead of folding the single caller into a spill-heavy function.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type F16LinearPlainFn =
    fn(&[[u16; 4]], usize, i32, i32, bool, bool, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) const F16_LINEAR_PLAIN: [F16LinearPlainFn; 3] = [
    sample_f16_linear_plain_rows_4quads,
    sample_f16_linear_plain_const_v_4quads,
    sample_f16_linear_plain_general_4quads,
];

/// Linear Rgba16F batch for plain POT repeat or clamp wraps, with the wrap kinds passed at
/// runtime; false when a sampled texel is infinity or NaN, or a repeat coordinate is past
/// the exact tap range. No kernel is retried: a failed fast kernel goes straight to scalar.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_linear_plain_4quads(
    pixels: &[[u16; 4]],
    w: usize,
    h: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let count = w.saturating_mul(h);
    if count == 0 || pixels.len() != count {
        return false;
    }
    let mut idx = 2usize;
    if v_quads_constant(v, qm) {
        idx = 1;
    } else if qm == 0xF && v_rows_uniform(v) && u_pairs_uniform_all(u) {
        idx = 0;
    }
    F16_LINEAR_PLAIN[idx](
        pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
    )
}

/// Samples one Rgba16F level for every active quad with `filter`; false when the level is not
/// Rgba16F storage or an axis needs the exact scalar wrap. Same taps and bilerp as the F32
/// kernel, with 4-wide half decode and one transpose per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = f16_level(level, state) else {
        return false;
    };
    let v_flipped;
    let v = if level.y_flipped {
        v_flipped = Lane16::splat_f32(1.0).sub(*v);
        &v_flipped
    } else {
        v
    };
    let (pixels, w, pot) = (level.pixels, level.w as usize, level.pot);
    let count = w.saturating_mul(level.h as usize);
    if count == 0 || pixels.len() != count {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if filter == FilterMode::Linear {
        if let (Some((xr, xb)), Some((yr, yb))) =
            (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
        {
            let h = level.h as usize;
            if sample_f16_linear_plain_4quads(pixels, w, h, xb, yb, xr, yr, u, v, qm, out) {
                return true;
            }
        }
    }
    let shift = level.w.trailing_zeros();
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_f16_level_quad_into(
            pixels, count, w, pot, shift, rs, rt, filter, u.0[q], v.0[q], out, q,
        ) {
            return false;
        }
    }
    true
}

/// One quad of [`sample_f16_level_4quads`], with taps gathered once and bilerp in `Lane4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f16_level_quad_into(
    pixels: &[[u16; 4]],
    count: usize,
    w: usize,
    pot: bool,
    shift: u32,
    rs: TapRule,
    rt: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let last = count.wrapping_sub(1);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys)) = (nearest_rule_4(rs, u), nearest_rule_4(rt, v)) else {
                return false;
            };
            let idx = f16_offsets(pot, xs, ys, shift, w, last);
            // The guard proves `last < pixels.len()`, so the tap gathers need no checks.
            if last >= pixels.len() {
                return false;
            }
            sample_f16_nearest_quad_into(pixels, idx, last, out, q);
        }
        FilterMode::Linear => {
            let (Some(x), Some(y)) = (fast_taps_rule(rs, u), fast_taps_rule(rt, v)) else {
                return false;
            };
            let p00 = f16_offsets(pot, x.0, y.0, shift, w, last);
            let p10 = f16_offsets(pot, x.1, y.0, shift, w, last);
            let p01 = f16_offsets(pot, x.0, y.1, shift, w, last);
            let p11 = f16_offsets(pot, x.1, y.1, shift, w, last);
            // The guard proves `last < pixels.len()`, so the tap gathers need no checks.
            if last >= pixels.len() {
                return false;
            }
            sample_f16_linear_quad_into(pixels, p00, p10, p01, p11, x.2, y.2, last, out, q);
        }
    }
    true
}

#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
mod plain_tests {
    use super::*;

    fn test_level(w: u32, h: u32, value: impl Fn(u32, u32, usize) -> u16) -> MipLevel {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                for c in 0..4 {
                    data.push(value(x, y, c));
                }
            }
        }
        MipLevel {
            width: w,
            height: h,
            depth: 1,
            format: TexFormat::Rgba16F,
            data: TexelData::F16(Rc::new(data)),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        }
    }

    fn lanes16(rows: [[f32; 4]; 4]) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_f32s(rows[q][0], rows[q][1], rows[q][2], rows[q][3])
        }))
    }

    fn state_for(wrap_s: WrapMode, wrap_t: WrapMode) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s,
            wrap_t,
            ..SamplerState::default()
        }
    }

    fn assert_quads_match_scalar(
        level: &MipLevel,
        us: &[[f32; 4]; 4],
        vs: &[[f32; 4]; 4],
        wrap_s: WrapMode,
        wrap_t: WrapMode,
        qm: u8,
        out: &[Lane16; 4],
        label: &str,
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                for c in 0..4 {
                    assert_eq!(
                        out[c].0[q].to_f32s(),
                        [7.0; 4],
                        "{label} inactive q{q} c{c}"
                    );
                }
                continue;
            }
            for l in 0..4 {
                let want = sample_level(
                    level,
                    us[q][l],
                    vs[q][l],
                    FilterMode::Linear,
                    wrap_s,
                    wrap_t,
                );
                for (c, &value) in want.iter().enumerate() {
                    assert_eq!(
                        out[c].0[q].to_f32s()[l].to_bits(),
                        value.to_bits(),
                        "{label} q{q} l{l} c{c}"
                    );
                }
            }
        }
    }

    /// Plain F16 kernels decode subnormals, signed zero, same-row and same-column taps bit-exactly.
    #[test]
    fn f16_plain_decode_edges_and_same_row_match_scalar() {
        let halves = [
            0x0000u16, 0x8000, 0x0001, 0x8001, 0x03ff, 0x83ff, 0x0400, 0x3c00, 0xbc00, 0x7bff,
            0xfbff,
        ];
        for &(w, h) in &[(4u32, 4u32), (5, 3)] {
            let level = test_level(w, h, |x, y, c| {
                halves[((x + y * 2 + c as u32) as usize) % halves.len()]
            });
            let wraps: &[WrapMode] = if w.is_power_of_two() && h.is_power_of_two() {
                &[WrapMode::ClampToEdge, WrapMode::Repeat]
            } else {
                &[WrapMode::ClampToEdge]
            };
            for &wrap in wraps {
                let state = state_for(wrap, wrap);
                let f16 = f16_level(&level, &state).expect("f16 level");
                let xr = wrap == WrapMode::Repeat;
                let (xb, yb) = ((w - 1) as i32, (h - 1) as i32);
                let mut us = [[0.0f32; 4]; 4];
                let mut vs = [[0.0f32; 4]; 4];
                for q in 0..4 {
                    let v = [0.0f32, 1.0, 0.375, 0.25][q];
                    for l in 0..4 {
                        us[q][l] = [0.0, 0.125, 0.5, 0.875, 1.0, 0.375][(q + l) % 6];
                        vs[q][l] = v;
                    }
                }
                let (u, v) = (lanes16(us), lanes16(vs));
                for &qm in &[0xFu8, 0x3, 0x5, 0xA] {
                    let sentinel = Lane16([Lane4::splat_f32(7.0); 4]);
                    let mut out = [sentinel; 4];
                    assert!(sample_f16_linear_plain_4quads(
                        f16.pixels, w as usize, h as usize, xb, yb, xr, xr, &u, &v, qm, &mut out,
                    ));
                    assert_quads_match_scalar(&level, &us, &vs, wrap, wrap, qm, &out, "const-v");
                    let mut direct = [sentinel; 4];
                    assert!(sample_f16_linear_plain_const_v_4quads(
                        f16.pixels,
                        w as usize,
                        xb,
                        yb,
                        xr,
                        xr,
                        &u,
                        &v,
                        qm,
                        &mut direct,
                    ));
                    for c in 0..4 {
                        for q in 0..4 {
                            assert_eq!(
                                direct[c].0[q].to_f32s(),
                                out[c].0[q].to_f32s(),
                                "const-v direct {w}x{h} {wrap:?} qm={qm:#x} q{q} c{c}"
                            );
                        }
                    }
                }
                let mut fine_us = [[0.0f32; 4]; 4];
                let mut fine_vs = [[0.0f32; 4]; 4];
                for q in 0..4 {
                    let qx = 8 * q;
                    let qy = 8 + 4 * q;
                    let ux = [
                        qx as f32 + 0.5,
                        qx as f32 + 1.5,
                        qx as f32 + 0.5,
                        qx as f32 + 1.5,
                    ];
                    let vy = [
                        qy as f32 + 0.5,
                        qy as f32 + 0.5,
                        qy as f32 + 1.5,
                        qy as f32 + 1.5,
                    ];
                    for l in 0..4 {
                        fine_us[q][l] = ux[l] / w as f32;
                        fine_vs[q][l] = vy[l] / h as f32;
                    }
                }
                let (fu, fv) = (lanes16(fine_us), lanes16(fine_vs));
                for &qm in &[0xFu8, 0x3, 0xC, 0x5] {
                    let sentinel = Lane16([Lane4::splat_f32(7.0); 4]);
                    let mut out = [sentinel; 4];
                    assert!(sample_f16_linear_plain_4quads(
                        f16.pixels, w as usize, h as usize, xb, yb, xr, xr, &fu, &fv, qm, &mut out,
                    ));
                    assert_quads_match_scalar(
                        &level, &fine_us, &fine_vs, wrap, wrap, qm, &out, "fine",
                    );
                }
            }
        }
    }

    /// Inf and NaN texels make every plain F16 kernel decline to the scalar path.
    #[test]
    fn f16_plain_kernels_decline_inf_and_nan_texels() {
        for &special in &[0x7c00u16, 0xfc00, 0x7e00, 0xffff] {
            let level = test_level(5, 3, |x, y, c| {
                if x == 2 && y == 1 && c == 3 {
                    special
                } else {
                    0x3c00
                }
            });
            let state = state_for(WrapMode::ClampToEdge, WrapMode::ClampToEdge);
            let f16 = f16_level(&level, &state).expect("f16 level");
            let us = [
                [0.1f32, 0.2, 0.3, 0.4],
                [0.25, 0.3, 0.35, 0.4],
                [0.5, 0.55, 0.6, 0.65],
                [0.7, 0.75, 0.8, 0.85],
            ];
            let vs = [[0.5f32; 4]; 4];
            let (u, v) = (lanes16(us), lanes16(vs));
            let mut out = [Lane16::zero(); 4];
            assert!(!sample_f16_linear_plain_4quads(
                f16.pixels, 5, 3, 4, 2, false, false, &u, &v, 0xF, &mut out,
            ));
            assert!(!sample_f16_linear_plain_const_v_4quads(
                f16.pixels, 5, 4, 2, false, false, &u, &v, 0xF, &mut out,
            ));
            assert!(!sample_f16_linear_plain_general_4quads(
                f16.pixels, 5, 4, 2, false, false, &u, &v, 0xF, &mut out,
            ));
            let fine_us = [[0.3f32, 0.5, 0.3, 0.5]; 4];
            let fine_vs = [[0.25f32, 0.25, 0.75, 0.75]; 4];
            let (fu, fv) = (lanes16(fine_us), lanes16(fine_vs));
            assert!(!sample_f16_linear_plain_rows_4quads(
                f16.pixels, 5, 4, 2, false, false, &fu, &fv, 0xF, &mut out,
            ));
            assert!(!sample_f16_linear_plain_4quads(
                f16.pixels, 5, 3, 4, 2, false, false, &fu, &fv, 0xF, &mut out,
            ));
        }
    }

    /// Plain SIMD half decode matches scalar `f16_to_f32` bit for bit for every finite half
    /// and flags every Inf/NaN half through `max_bits`.
    #[test]
    fn f16_plain_decode_matches_scalar_for_every_half_pattern() {
        let mut pixels = [[0u16; 4]; 1];
        for h in 0..=0xffffu16 {
            pixels[0] = [h, h ^ 0x8000, h, 0x3c00];
            let (decoded, max_bits) = f16_plain_texel_at(&pixels, 0, 0, i32x4_splat(0));
            let finite = (h & 0x7fff) < 0x7c00;
            assert_eq!(
                f16_max_finite(max_bits),
                finite,
                "half {h:#06x} finite flag"
            );
            assert_eq!(f16_has_special(max_bits), !finite, "half {h:#06x} special");
            if !finite {
                continue;
            }
            let got = decoded.to_f32s();
            let want = [f16_to_f32(h), f16_to_f32(h ^ 0x8000), f16_to_f32(h), 1.0];
            for (c, w) in want.iter().enumerate() {
                assert_eq!(got[c].to_bits(), w.to_bits(), "half {h:#06x} channel {c}",);
            }
        }
    }

    /// Plain F16 single-row, single-column and single-texel tap fast paths match scalar bit
    /// for bit on subnormals, signed zero, NPOT and partial quads; a zero-fraction row pair
    /// with distinct rows keeps the exact scalar lerp.
    #[test]
    fn f16_plain_edge_taps_match_scalar() {
        let halves = [
            0x0000u16, 0x8000, 0x0001, 0x8001, 0x03ff, 0x83ff, 0x0400, 0x3c00, 0xbc00, 0x7bff,
            0xfbff,
        ];
        for &(w, h) in &[(4u32, 4u32), (5, 3), (1, 4), (4, 1), (1, 1), (8, 2)] {
            let level = test_level(w, h, |x, y, c| {
                halves[((x * 3 + y * 5 + c as u32) as usize) % halves.len()]
            });
            let wraps: &[WrapMode] = if w.is_power_of_two() && h.is_power_of_two() {
                &[WrapMode::ClampToEdge, WrapMode::Repeat]
            } else {
                &[WrapMode::ClampToEdge]
            };
            for &wrap in wraps {
                let state = state_for(wrap, wrap);
                let f16 = f16_level(&level, &state).expect("f16 level");
                let xr = wrap == WrapMode::Repeat;
                let (xb, yb) = ((w - 1) as i32, (h - 1) as i32);
                let edge_coords = [0.0f32, 1.0, -0.5, 1.5];
                let mut us = [[0.0f32; 4]; 4];
                let mut vs = [[0.0f32; 4]; 4];
                for q in 0..4 {
                    us[q] = [edge_coords[q]; 4];
                    vs[q] = [edge_coords[(q + 1) & 3]; 4];
                }
                let (u, v) = (lanes16(us), lanes16(vs));
                for &qm in &[0xFu8, 0x3, 0x5, 0xA, 0x1] {
                    let sentinel = Lane16([Lane4::splat_f32(7.0); 4]);
                    let mut out = [sentinel; 4];
                    assert!(sample_f16_linear_plain_4quads(
                        f16.pixels, w as usize, h as usize, xb, yb, xr, xr, &u, &v, qm, &mut out,
                    ));
                    assert_quads_match_scalar(&level, &us, &vs, wrap, wrap, qm, &out, "edge");
                    let mut direct = [sentinel; 4];
                    assert!(sample_f16_linear_plain_const_v_4quads(
                        f16.pixels,
                        w as usize,
                        xb,
                        yb,
                        xr,
                        xr,
                        &u,
                        &v,
                        qm,
                        &mut direct,
                    ));
                    for c in 0..4 {
                        for q in 0..4 {
                            assert_eq!(
                                direct[c].0[q].to_f32s(),
                                out[c].0[q].to_f32s(),
                                "edge direct {w}x{h} {wrap:?} qm={qm:#x} q{q} c{c}",
                            );
                        }
                    }
                }
                if w > 1 && h > 1 {
                    let mut us2 = [[0.0f32; 4]; 4];
                    let mut vs2 = [[0.0f32; 4]; 4];
                    for q in 0..4 {
                        us2[q] = [
                            0.5 / w as f32,
                            1.5 / w as f32,
                            0.5 / w as f32,
                            1.5 / w as f32,
                        ];
                        vs2[q] = [0.5 / h as f32; 4];
                    }
                    let (u2, v2) = (lanes16(us2), lanes16(vs2));
                    for &qm in &[0xFu8, 0x6, 0x9] {
                        let sentinel = Lane16([Lane4::splat_f32(7.0); 4]);
                        let mut out = [sentinel; 4];
                        assert!(sample_f16_linear_plain_4quads(
                            f16.pixels, w as usize, h as usize, xb, yb, xr, xr, &u2, &v2, qm,
                            &mut out,
                        ));
                        assert_quads_match_scalar(
                            &level,
                            &us2,
                            &vs2,
                            wrap,
                            wrap,
                            qm,
                            &out,
                            "zero-frac",
                        );
                    }
                }
            }
        }
    }

    /// Inf and NaN texels still decline on the single-row, single-column and single-texel
    /// edge paths.
    #[test]
    fn f16_plain_edge_paths_decline_inf_and_nan_texels() {
        for &special in &[0x7c00u16, 0xfc00, 0x7e00, 0xffff] {
            let level = test_level(4, 4, |x, y, c| {
                if x == 0 && y == 0 && c == 0 {
                    special
                } else {
                    0x3c00
                }
            });
            let state = state_for(WrapMode::ClampToEdge, WrapMode::ClampToEdge);
            let f16 = f16_level(&level, &state).expect("f16 level");
            let mut out = [Lane16::zero(); 4];
            for &(u_coord, v_coord) in &[(0.0f32, 0.0f32), (0.125, 0.0), (0.0, 0.125)] {
                let us = [[u_coord; 4]; 4];
                let vs = [[v_coord; 4]; 4];
                let (u, v) = (lanes16(us), lanes16(vs));
                assert!(!sample_f16_linear_plain_4quads(
                    f16.pixels, 4, 4, 3, 3, false, false, &u, &v, 0xF, &mut out,
                ));
                assert!(!sample_f16_linear_plain_const_v_4quads(
                    f16.pixels, 4, 3, 3, false, false, &u, &v, 0xF, &mut out,
                ));
            }
        }
    }
}

#[cfg(test)]
mod y_flip_tests {
    use super::*;

    fn pattern_level(flipped: bool) -> MipLevel {
        let mut data = Vec::with_capacity(64);
        for r in 0..4u32 {
            let y = if flipped { 3 - r } else { r };
            for x in 0..4u32 {
                for c in 0..4u32 {
                    data.push(f32_to_f16(((x * 3 + y * 5 + c * 7) % 17) as f32 / 16.0));
                }
            }
        }
        let mut level = MipLevel::new(4, 4, 1, TexFormat::Rgba16F, TexelData::F16(Rc::new(data)));
        level.set_y_flipped(flipped);
        level
    }

    fn assert_matches_scalar(
        level: &MipLevel,
        state: &SamplerState,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        out: &[Lane16; 4],
        qm: u8,
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let (us, vs) = (u.0[q].to_f32s(), v.0[q].to_f32s());
            for l in 0..4 {
                let t = if level.y_flipped() {
                    1.0 - vs[l]
                } else {
                    vs[l]
                };
                let want = sample_level(level, us[l], t, filter, state.wrap_s, state.wrap_t);
                for c in 0..4 {
                    let got = out[c].0[q].to_f32s()[l];
                    assert_eq!(got.to_bits(), want[c].to_bits(), "q{q} l{l} c{c}");
                }
            }
        }
    }

    #[test]
    fn y_flipped_f16_sampling_matches_scalar_for_both_filters() {
        let u = Lane16([Lane4::from_f32s(0.1, 0.3, 0.6, 0.85); 4]);
        let v = Lane16([Lane4::from_f32s(0.15, 0.35, 0.65, 0.8); 4]);
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            for flipped in [false, true] {
                let level = pattern_level(flipped);
                let mut out = [Lane16::zero(); 4];
                assert!(sample_f16_level_4quads(
                    &level, &state, filter, &u, &v, 0xF, &mut out
                ));
                assert_matches_scalar(&level, &state, filter, &u, &v, &out, 0xF);
                let mut cube = [Lane16::zero(); 4];
                assert!(cube_f16_level_quad_into(
                    &level, &state, filter, &u.0[0], &v.0[0], &mut cube, 0
                ));
                assert_matches_scalar(&level, &state, filter, &u, &v, &cube, 0x1);
                if flipped {
                    let mut wrong = level.clone();
                    wrong.set_y_flipped(false);
                    let mut bad = [Lane16::zero(); 4];
                    assert!(sample_f16_level_4quads(
                        &wrong, &state, filter, &u, &v, 0xF, &mut bad
                    ));
                    assert_ne!(bad[0].0[0].to_bits(), out[0].0[0].to_bits());
                }
            }
        }
    }
}
