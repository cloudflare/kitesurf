// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// One U8 sRGB level's pixels and resolved wraps for the sRGB 4-quad kernels.
#[derive(Clone, Copy)]
pub(super) struct SrgbLevel<'a> {
    pub(super) pixels: &'a [[u8; 4]],
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) pot: bool,
    pub(super) ws: AxisWrap,
    pub(super) wt: AxisWrap,
}

/// Resolves an sRGB U8 level to the sRGB kernels, or `None` for other storage or a short buffer.
#[inline(always)]
pub(super) fn srgb_u8_level<'a>(
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<SrgbLevel<'a>> {
    if !level.is_srgb() || level.y_flipped() {
        return None;
    }
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    let pixels = bytes.as_chunks::<4>().0.get(..count)?;
    Some(SrgbLevel {
        pixels,
        w,
        h,
        pot: w.is_power_of_two() && h.is_power_of_two(),
        ws: axis_wrap(w, state.wrap_s),
        wt: axis_wrap(h, state.wrap_t),
    })
}

/// One sRGB texel from a level's pixel slice as linear RGBA, zero when out of bounds.
#[inline(always)]
pub(super) fn fetch_srgb_lane(pixels: &[[u8; 4]], index: usize) -> Lane4 {
    match pixels.get(index) {
        Some(px) => srgb_u8_to_lane4(*px),
        None => Lane4::zero(),
    }
}

/// Bilinear taps for one sRGB axis, matching scalar `wrap_coord` bit for bit.
#[inline(always)]
pub(super) fn srgb_axis_taps(wrap: AxisWrap, c: Lane4, size: u32) -> QuadAxis {
    // The POT-mirror fast path can shift the fraction when both taps coincide; the exact
    // path keeps the scalar `wrap_coord` fraction and result.
    if matches!(wrap, AxisWrap::Mirror(_)) {
        axis_taps_4_exact(wrap, c.to_f32s(), size)
    } else {
        match fast_taps_axis(wrap, c) {
            Some(taps) => taps,
            None => axis_taps_4_exact(wrap, c.to_f32s(), size),
        }
    }
}

/// All four lanes of four shared sRGB corners, hoisting the horizontal differences.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn srgb_blend_uniform_corners(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let dx0 = c10.sub(c00);
    let dx1 = c11.sub(c01);
    let lane = |l: usize| {
        let fxl = splat_lane4(fx, l);
        let fyl = splat_lane4(fy, l);
        let top = c00.add(dx0.mul(fxl));
        let bot = c01.add(dx1.mul(fxl));
        top.add(bot.sub(top).mul(fyl))
    };
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// Blends one sRGB lane from four decoded corners, matching `blend_rgba_splat` bit for bit.
#[inline(always)]
fn srgb_blend_lane(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
    l: usize,
) -> Lane4 {
    blend_rgba_splat(c00, c10, c01, c11, splat_lane4(fx, l), splat_lane4(fy, l))
}

/// Bilinear sRGB blend of one quad from its per-lane corner indices, masked for POT levels
/// and bounds-checked for NPOT ones.
#[inline(always)]
fn srgb_linear_quad_indices(
    pixels: &[[u8; 4]],
    idx: [[usize; 4]; 4],
    fx: Lane4,
    fy: Lane4,
    mask: Option<usize>,
) -> [Lane4; 4] {
    let texel = |i: usize| match mask {
        Some(mask) => srgb_u8_to_lane4(pixels[i & mask]),
        None => fetch_srgb_lane(pixels, i),
    };
    let mut lanes = [Lane4::zero(); 4];
    for (l, lane) in lanes.iter_mut().enumerate() {
        *lane = srgb_blend_lane(
            texel(idx[0][l]),
            texel(idx[1][l]),
            texel(idx[2][l]),
            texel(idx[3][l]),
            fx,
            fy,
            l,
        );
    }
    Lane4::transpose4(lanes)
}

/// Bilinear sRGB blend of one POT quad from its resolved axis taps.
#[inline(always)]
pub(super) fn srgb_linear_pot_color(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let pixels = level.pixels;
    let Some(mask) = pixels.len().checked_sub(1) else {
        return [Lane4::zero(); 4];
    };
    let shift = level.w.trailing_zeros();
    let (x0, x1) = (tap_array(x.0), tap_array(x.1));
    let (y0, y1) = (tap_array(y.0), tap_array(y.1));
    let offset = |ys: [usize; 4], xs: [usize; 4]| -> [usize; 4] {
        core::array::from_fn(|l| ((ys[l] << shift) | xs[l]) & mask)
    };
    srgb_linear_quad_indices(
        pixels,
        [
            offset(y0, x0),
            offset(y0, x1),
            offset(y1, x0),
            offset(y1, x1),
        ],
        x.2,
        y.2,
        Some(mask),
    )
}

/// Outlined [`srgb_linear_pot_color`] written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_color_into(
    level: &SrgbLevel<'_>,
    x: QuadAxis,
    y: QuadAxis,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
}

/// Bilinear sRGB blend of one NPOT quad from its resolved axis taps.
#[inline(always)]
pub(super) fn srgb_linear_npot_color(
    level: &SrgbLevel<'_>,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    if level.pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let row = level.w as usize;
    let (x0, x1) = (tap_array(x.0), tap_array(x.1));
    let (y0, y1) = (tap_array(y.0), tap_array(y.1));
    let offset = |ys: [usize; 4], xs: [usize; 4]| -> [usize; 4] {
        core::array::from_fn(|l| ys[l] * row + xs[l])
    };
    srgb_linear_quad_indices(
        level.pixels,
        [
            offset(y0, x0),
            offset(y0, x1),
            offset(y1, x0),
            offset(y1, x1),
        ],
        x.2,
        y.2,
        None,
    )
}

/// Bilinear sRGB sample of one quad from resolved axis taps, POT or NPOT.
#[inline(always)]
fn srgb_linear_taps_color(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    if level.pot {
        srgb_linear_pot_color(level, x, y)
    } else {
        srgb_linear_npot_color(level, x, y)
    }
}

/// Cold per-quad fallback for sRGB linear coords past the vector tap range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_quad_exact_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = axis_taps_4_exact(level.ws, u.to_f32s(), level.w);
    let y = axis_taps_4_exact(level.wt, v.to_f32s(), level.h);
    let color = srgb_linear_taps_color(level, x, y);
    write_quad_into(out, q, color);
}

/// Bilinear sRGB POT quad written straight into `out[q]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_pot_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if let (Some((xr, xb)), Some((yr, yb))) = (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
    {
        if let Some((x, y)) = fast_taps_pot_pair_dyn(xb, yb, xr, yr, u, v) {
            write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
            return;
        }
    }
    srgb_linear_quad_exact_into(level, u, v, out, q);
}

/// Bilinear sRGB NPOT quad written straight into `out[q]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn srgb_linear_npot_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if !matches!(level.ws, AxisWrap::Mirror(_)) && !matches!(level.wt, AxisWrap::Mirror(_)) {
        if let (Some(x), Some(y)) = (fast_taps_axis(level.ws, u), fast_taps_axis(level.wt, v)) {
            write_quad_into(out, q, srgb_linear_npot_color(level, x, y));
            return;
        }
    }
    srgb_linear_quad_exact_into(level, u, v, out, q);
}

/// Nearest sRGB sample of one quad: decode the four taps to linear, transpose once.
#[inline(always)]
pub(super) fn srgb_nearest_color(level: &SrgbLevel<'_>, u: Lane4, v: Lane4) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let xs = match nearest_rule_4(TapRule::from_axis(level.ws), u) {
        Some(taps) => tap_array(taps),
        None => nearest_tap_4_exact(level.ws, u.to_f32s(), level.w),
    };
    let ys = match nearest_rule_4(TapRule::from_axis(level.wt), v) {
        Some(taps) => tap_array(taps),
        None => nearest_tap_4_exact(level.wt, v.to_f32s(), level.h),
    };
    let shift = level.w.trailing_zeros();
    let mask = pixels.len() - 1;
    let row = level.w as usize;
    let mut lanes = [Lane4::zero(); 4];
    for (l, lane) in lanes.iter_mut().enumerate() {
        if level.pot {
            *lane = srgb_u8_to_lane4(pixels[((ys[l] << shift) | xs[l]) & mask]);
        } else {
            *lane = fetch_srgb_lane(pixels, ys[l] * row + xs[l]);
        }
    }
    Lane4::transpose4(lanes)
}

/// One quad's linear sRGB color from a resolved level.
#[inline(always)]
pub(super) fn srgb_level_quad(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
) -> [Lane4; 4] {
    match filter {
        FilterMode::Linear => srgb_linear_taps_color(
            level,
            srgb_axis_taps(level.ws, u, level.w),
            srgb_axis_taps(level.wt, v, level.h),
        ),
        FilterMode::Nearest => srgb_nearest_color(level, u, v),
    }
}

/// One quad's sRGB color from a resolved level, written straight into `out[q]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_level_quad_into(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    match filter {
        FilterMode::Linear if level.pot => srgb_linear_pot_quad_into(level, u, v, out, q),
        FilterMode::Linear => srgb_linear_npot_quad_into(level, u, v, out, q),
        FilterMode::Nearest => write_quad_into(out, q, srgb_nearest_color(level, u, v)),
    }
}

/// Samples one resolved sRGB U8 level for every active quad with `filter`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_srgb_level_4quads(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if filter == FilterMode::Linear && level.pot {
        if let (Some((xr, xb)), Some((yr, yb))) =
            (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
        {
            match (xr, yr) {
                (true, true) => {
                    sample_srgb_linear_pot_4quads_plain::<true, true>(level, xb, yb, u, v, qm, out)
                }
                (true, false) => {
                    sample_srgb_linear_pot_4quads_plain::<true, false>(level, xb, yb, u, v, qm, out)
                }
                (false, true) => {
                    sample_srgb_linear_pot_4quads_plain::<false, true>(level, xb, yb, u, v, qm, out)
                }
                (false, false) => sample_srgb_linear_pot_4quads_plain::<false, false>(
                    level, xb, yb, u, v, qm, out,
                ),
            }
            return;
        }
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        srgb_level_quad_into(level, filter, u.0[q], v.0[q], out, q);
    }
}

/// Samples one sRGB U8 level for every active quad with `filter`; false for other storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_srgb_u8_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = srgb_u8_level(level, state) else {
        return false;
    };
    sample_srgb_level_4quads(&level, filter, u, v, qm, out);
    true
}

/// Mipmapped sRGB U8 sampling for all four quads; false when a level needs the scalar path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_srgb_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = base;
    let max = levels.len().saturating_sub(1);
    let mag_rho_sq = state.mag_rho_sq();
    let (w_f, h_f) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let rho = quad_rho_sq_scaled(u.0[q], v.0[q], w_f, h_f);
        if state.min_lod <= 0.0 && rho <= mag_rho_sq {
            let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
                return false;
            };
            srgb_level_quad_into(&level, state.mag_filter, u.0[q], v.0[q], out, q);
            continue;
        }
        let lod = quad_log2(Lane4::splat_f32(rho))
            .mul(Lane4::splat_f32(0.5))
            .add(Lane4::splat_f32(state.lod_bias))
            .max(Lane4::splat_f32(state.min_lod))
            .min(Lane4::splat_f32(state.max_lod))
            // `f32::MAX` keeps an infinite rho finite, as the scalar `fast_log2_f32` did.
            .min(Lane4::splat_f32(f32::MAX));
        let (lo, hi, frac) = mip_levels_4(lod, state.mip_filter, max);
        // `lod <= 0` (or a non-finite one) selects the mag filter, as `sample_levels_quad` does.
        let filter = mip_filter(mag_bits_4(lod), q, state);
        let low_level = packed_level_at(lo, q);
        let high_level = packed_level_at(hi, q);
        let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        if low_level == high_level {
            srgb_level_quad_into(&low, filter, u.0[q], v.0[q], out, q);
            continue;
        }
        let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let a = srgb_level_quad(&low, filter, u.0[q], v.0[q]);
        let b = srgb_level_quad(&high, filter, u.0[q], v.0[q]);
        write_lerp_into(out, q, a, b, Lane4::splat_f32(lane_f32(frac, q)));
    }
    true
}

/// Fast 16-wide explicit-LOD sRGB U8 path; false hands the batch to the per-lane sampler.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_srgb_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        // A quad's own LOD replicated across the batch, so the plan helpers see one plan.
        let lq = Lane16([lod.0[q]; 4]);
        let bit = 1u8 << q;
        // POM and steep-POM fetch at `lod <= 0`: one mag-filtered level-0 fetch.
        if state.base_level == 0 && state.min_lod <= 0.0 && lod_le_zero(&lq, bit) {
            let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
                return false;
            };
            srgb_level_quad_into(&level, state.mag_filter, u.0[q], v.0[q], out, q);
            continue;
        }
        // A uniform positive integer LOD is one level in every mip mode, so it needs no blend.
        if state.mip_filter != MipFilterMode::None {
            if let Some(idx) = uniform_integer_lod(&lq, bit, state, max) {
                let Some(level) = levels.get(idx).and_then(|l| srgb_u8_level(l, state)) else {
                    return false;
                };
                srgb_level_quad_into(&level, state.min_filter, u.0[q], v.0[q], out, q);
                continue;
            }
        }
        let Some((lo, hi, mag_bits)) = lod_plan_4quads(&lq, state.mip_filter, state, max, bit)
        else {
            return false;
        };
        let filter = mip_filter(mag_bits, q, state);
        let low_level = packed_level_at(lo, q);
        let high_level = packed_level_at(hi, q);
        let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        if low_level == high_level {
            srgb_level_quad_into(&low, filter, u.0[q], v.0[q], out, q);
            continue;
        }
        let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let a = srgb_level_quad(&low, filter, u.0[q], v.0[q]);
        let b = srgb_level_quad(&high, filter, u.0[q], v.0[q]);
        let f = lod_quad_frac(lod.0[q], low_level, state, max as f32);
        write_lerp_into(out, q, a, b, f);
    }
    true
}
