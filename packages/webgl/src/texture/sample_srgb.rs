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

/// One horizontal sRGB lerp; the order matches `blend_rgba_splat` bit for bit.
#[inline(always)]
pub(super) fn srgb_blend_horizontal(c00: Lane4, c10: Lane4, fx: Lane4) -> Lane4 {
    c00.add(c10.sub(c00).mul(fx))
}

/// Blends one lane of four already-decoded sRGB corners.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn srgb_blend_corners<const L: usize>(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> Lane4 {
    blend_rgba_splat(c00, c10, c01, c11, splat_lane4(fx, L), splat_lane4(fy, L))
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

/// One NPOT sRGB linear lane from four corner indices.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_lane_npot(
    pixels: &[[u8; 4]],
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    fx: Lane4,
    fy: Lane4,
    l: usize,
) -> Lane4 {
    blend_rgba_splat(
        fetch_srgb_lane(pixels, a),
        fetch_srgb_lane(pixels, b),
        fetch_srgb_lane(pixels, c),
        fetch_srgb_lane(pixels, d),
        splat_lane4(fx, l),
        splat_lane4(fy, l),
    )
}

/// POT sRGB quad whose top and bottom lanes share X taps and whose rows are uniform;
/// decodes each column's four corners once and blends both lanes of that column.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_two_columns(
    pixels: &[[u8; 4]],
    mask: usize,
    r0: usize,
    r1: usize,
    x0: v128,
    x1: v128,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
    let (xb0, xb1) = (tap_lane::<1>(x0), tap_lane::<1>(x1));
    let left = (
        srgb_u8_to_lane4(pixels[(r0 | xa0) & mask]),
        srgb_u8_to_lane4(pixels[(r0 | xa1) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xa0) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xa1) & mask]),
    );
    let lane0 = srgb_blend_corners::<0>(left.0, left.1, left.2, left.3, fx, fy);
    let lane2 = srgb_blend_corners::<2>(left.0, left.1, left.2, left.3, fx, fy);
    let right = (
        srgb_u8_to_lane4(pixels[(r0 | xb0) & mask]),
        srgb_u8_to_lane4(pixels[(r0 | xb1) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xb0) & mask]),
        srgb_u8_to_lane4(pixels[(r1 | xb1) & mask]),
    );
    Lane4::transpose4([
        lane0,
        srgb_blend_corners::<1>(right.0, right.1, right.2, right.3, fx, fy),
        lane2,
        srgb_blend_corners::<3>(right.0, right.1, right.2, right.3, fx, fy),
    ])
}

/// General 4-lane POT sRGB decode, kept out of line so the plain batch keeps its fast
/// path compact; one lane at a time keeps this body spill-free.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_general(
    pixels: &[[u8; 4]],
    i00: Tap4,
    i10: Tap4,
    i01: Tap4,
    i11: Tap4,
    fx: Lane4,
    fy: Lane4,
) -> [Lane4; 4] {
    let Some(mask) = pixels.len().checked_sub(1) else {
        return [Lane4::zero(); 4];
    };
    let (a, b, c, d) = (
        tap_array(i00),
        tap_array(i10),
        tap_array(i01),
        tap_array(i11),
    );
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let fx = Lane4::splat_f32(fxs[l]);
        let top = srgb_blend_horizontal(
            srgb_u8_to_lane4(pixels[a[l] & mask]),
            srgb_u8_to_lane4(pixels[b[l] & mask]),
            fx,
        );
        let bot = srgb_blend_horizontal(
            srgb_u8_to_lane4(pixels[c[l] & mask]),
            srgb_u8_to_lane4(pixels[d[l] & mask]),
            fx,
        );
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    Lane4::transpose4(lanes)
}

/// Bilinear sRGB blend of one POT quad from its resolved axis taps.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_color(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let (fx, fy) = (x.2, y.2);
    let mask = pixels.len() - 1;
    let shift = level.w.trailing_zeros();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (i00, i10, i01, i11) = {
        let r0 = i32x4_shl(y.0, shift);
        let r1 = i32x4_shl(y.1, shift);
        (
            v128_or(r0, x.0),
            v128_or(r0, x.1),
            v128_or(r1, x.0),
            v128_or(r1, x.1),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (i00, i10, i01, i11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let offsets = |ys: [usize; 4], xs: [usize; 4]| {
            [
                ((ys[0] << shift) | xs[0]) & mask,
                ((ys[1] << shift) | xs[1]) & mask,
                ((ys[2] << shift) | xs[2]) & mask,
                ((ys[3] << shift) | xs[3]) & mask,
            ]
        };
        (
            offsets(y0, x0),
            offsets(y0, x1),
            offsets(y1, x0),
            offsets(y1, x1),
        )
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Magnified quads share corner texels across lanes; decode each shared corner once.
        let rows_same = rows_uniform(y.0, y.1);
        if x_taps_uniform(x.0, x.1) {
            if rows_same {
                let c00 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i00) & mask]);
                let c10 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i10) & mask]);
                let c01 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i01) & mask]);
                let c11 = srgb_u8_to_lane4(pixels[tap_lane::<0>(i11) & mask]);
                return srgb_blend_uniform_corners(c00, c10, c01, c11, fx, fy);
            }
            if rows_paired(y.0, y.1) {
                let top = (
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i00) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i10) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i01) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<0>(i11) & mask]),
                );
                let bot = (
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i00) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i10) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i01) & mask]),
                    srgb_u8_to_lane4(pixels[tap_lane::<2>(i11) & mask]),
                );
                return Lane4::transpose4([
                    srgb_blend_corners::<0>(top.0, top.1, top.2, top.3, fx, fy),
                    srgb_blend_corners::<1>(top.0, top.1, top.2, top.3, fx, fy),
                    srgb_blend_corners::<2>(bot.0, bot.1, bot.2, bot.3, fx, fy),
                    srgb_blend_corners::<3>(bot.0, bot.1, bot.2, bot.3, fx, fy),
                ]);
            }
        }
        if rows_same && x_pairs_uniform(x.0, x.1) {
            let (r0, r1) = (tap_lane::<0>(y.0) << shift, tap_lane::<0>(y.1) << shift);
            return srgb_linear_pot_two_columns(pixels, mask, r0, r1, x.0, x.1, fx, fy);
        }
    }
    srgb_linear_pot_general(pixels, i00, i10, i01, i11, fx, fy)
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
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_npot_color(
    level: &SrgbLevel<'_>,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let pixels = level.pixels;
    if pixels.is_empty() {
        return [Lane4::zero(); 4];
    }
    let (fx, fy) = (x.2, y.2);
    let row = level.w as usize;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (i00, i10, i01, i11) = {
        let wv = i32x4_splat(row as i32);
        let r0 = i32x4_mul(y.0, wv);
        let r1 = i32x4_mul(y.1, wv);
        (
            tap_array(i32x4_add(r0, x.0)),
            tap_array(i32x4_add(r0, x.1)),
            tap_array(i32x4_add(r1, x.0)),
            tap_array(i32x4_add(r1, x.1)),
        )
    };
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let (i00, i10, i01, i11) = {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let offsets = |ys: [usize; 4], xs: [usize; 4]| {
            [
                ys[0] * row + xs[0],
                ys[1] * row + xs[1],
                ys[2] * row + xs[2],
                ys[3] * row + xs[3],
            ]
        };
        (
            offsets(y0, x0),
            offsets(y0, x1),
            offsets(y1, x0),
            offsets(y1, x1),
        )
    };
    let [a0, a1, a2, a3] = i00;
    let [b0, b1, b2, b3] = i10;
    let [c0, c1, c2, c3] = i01;
    let [d0, d1, d2, d3] = i11;
    Lane4::transpose4([
        srgb_linear_lane_npot(pixels, a0, b0, c0, d0, fx, fy, 0),
        srgb_linear_lane_npot(pixels, a1, b1, c1, d1, fx, fy, 1),
        srgb_linear_lane_npot(pixels, a2, b2, c2, d2, fx, fy, 2),
        srgb_linear_lane_npot(pixels, a3, b3, c3, d3, fx, fy, 3),
    ])
}

/// Bilinear sRGB blend of one quad from its resolved axis taps.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_quad_taps(level: &SrgbLevel<'_>, x: QuadAxis, y: QuadAxis) -> [Lane4; 4] {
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
    let color = srgb_linear_quad_taps(level, x, y);
    write_quad_into(out, q, color);
}

/// Bilinear sRGB sample of one quad: decode taps to linear, blend in f32, transpose once.
#[inline(always)]
pub(super) fn srgb_linear_quad(level: &SrgbLevel<'_>, u: Lane4, v: Lane4) -> [Lane4; 4] {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    srgb_linear_quad_taps(level, x, y)
}

/// Cold mirrored POT sRGB quad written straight into `out[q]`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_mirror_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    write_quad_into(out, q, srgb_linear_pot_color(level, x, y));
}

/// Bilinear sRGB POT quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_pot_quad_into(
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
        srgb_linear_quad_exact_into(level, u, v, out, q);
        return;
    }
    srgb_linear_pot_mirror_into(level, u, v, out, q);
}

/// Cold mirrored NPOT sRGB quad written straight into `out[q]`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_npot_mirror_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let x = srgb_axis_taps(level.ws, u, level.w);
    let y = srgb_axis_taps(level.wt, v, level.h);
    write_quad_into(out, q, srgb_linear_npot_color(level, x, y));
}

/// Bilinear sRGB NPOT quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_linear_npot_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if matches!(level.ws, AxisWrap::Mirror(_)) || matches!(level.wt, AxisWrap::Mirror(_)) {
        srgb_linear_npot_mirror_into(level, u, v, out, q);
        return;
    }
    if let (Some(x), Some(y)) = (fast_taps_axis(level.ws, u), fast_taps_axis(level.wt, v)) {
        write_quad_into(out, q, srgb_linear_npot_color(level, x, y));
        return;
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
        Some(taps) => taps,
        None => tap4_from_array(nearest_tap_4_exact(level.ws, u.to_f32s(), level.w)),
    };
    let ys = match nearest_rule_4(TapRule::from_axis(level.wt), v) {
        Some(taps) => taps,
        None => tap4_from_array(nearest_tap_4_exact(level.wt, v.to_f32s(), level.h)),
    };
    if level.pot {
        let mask = pixels.len() - 1;
        let shift = level.w.trailing_zeros();
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let offsets = tap_array(v128_or(i32x4_shl(ys, shift), xs));
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let offsets = core::array::from_fn(|l| ((ys[l] << shift) | xs[l]) & mask);
        let [o0, o1, o2, o3] = offsets;
        Lane4::transpose4([
            srgb_u8_to_lane4(pixels[o0 & mask]),
            srgb_u8_to_lane4(pixels[o1 & mask]),
            srgb_u8_to_lane4(pixels[o2 & mask]),
            srgb_u8_to_lane4(pixels[o3 & mask]),
        ])
    } else {
        let row = level.w as usize;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let offsets = tap_array(i32x4_add(i32x4_mul(ys, i32x4_splat(row as i32)), xs));
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        let offsets = core::array::from_fn(|l| ys[l] * row + xs[l]);
        let [o0, o1, o2, o3] = offsets;
        Lane4::transpose4([
            fetch_srgb_lane(pixels, o0),
            fetch_srgb_lane(pixels, o1),
            fetch_srgb_lane(pixels, o2),
            fetch_srgb_lane(pixels, o3),
        ])
    }
}

/// Nearest sRGB quad written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn srgb_nearest_quad_into(
    level: &SrgbLevel<'_>,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, srgb_nearest_color(level, u, v));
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
        FilterMode::Linear => srgb_linear_quad(level, u, v),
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
        FilterMode::Nearest => srgb_nearest_quad_into(level, u, v, out, q),
    }
}

/// One quad's linear sRGB color from a resolved level, written straight into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_srgb_u8_level_quad_into(
    level: &SrgbLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    srgb_level_quad_into(level, filter, u, v, out, q);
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
    if filter == FilterMode::Linear {
        if level.pot {
            if let (Some((xr, xb)), Some((yr, yb))) =
                (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
            {
                match (xr, yr) {
                    (true, true) => sample_srgb_linear_pot_4quads_plain::<true, true>(
                        level, xb, yb, u, v, qm, out,
                    ),
                    (true, false) => sample_srgb_linear_pot_4quads_plain::<true, false>(
                        level, xb, yb, u, v, qm, out,
                    ),
                    (false, true) => sample_srgb_linear_pot_4quads_plain::<false, true>(
                        level, xb, yb, u, v, qm, out,
                    ),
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
            if level.pot {
                srgb_linear_pot_quad_into(level, u.0[q], v.0[q], out, q);
            } else {
                srgb_linear_npot_quad_into(level, u.0[q], v.0[q], out, q);
            }
        }
    } else {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            srgb_nearest_quad_into(level, u.0[q], v.0[q], out, q);
        }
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

/// Cold divergent-level arm of [`sample_2d_mip_srgb_16`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_srgb_16_divergent(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| srgb_u8_level(l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = &high else {
                sample_srgb_u8_level_quad_into(&low, key.0, u.0[q], v.0[q], out, q);
                continue;
            };
            let f = Lane4::splat_f32(lane_f32(frac, q));
            let a = srgb_level_quad(&low, key.0, u.0[q], v.0[q]);
            let b = srgb_level_quad(high, key.0, u.0[q], v.0[q]);
            write_lerp_into(out, q, a, b, f);
        }
    }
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
    if qm == 0 {
        return true;
    }
    let max = levels.len().saturating_sub(1);
    // One rho per active quad, so the LOD vector is built once for the whole batch.
    let mag_rho_sq = state.mag_rho_sq();
    let (w_f, h_f) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    let mut magnified = state.min_lod <= 0.0;
    let (mut r0, mut r1, mut r2, mut r3) = (1.0f32, 1.0f32, 1.0f32, 1.0f32);
    if qm & 1 != 0 {
        let r = quad_rho_sq_scaled(u.0[0], v.0[0], w_f, h_f);
        r0 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 2 != 0 {
        let r = quad_rho_sq_scaled(u.0[1], v.0[1], w_f, h_f);
        r1 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 4 != 0 {
        let r = quad_rho_sq_scaled(u.0[2], v.0[2], w_f, h_f);
        r2 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 8 != 0 {
        let r = quad_rho_sq_scaled(u.0[3], v.0[3], w_f, h_f);
        r3 = r;
        magnified &= r <= mag_rho_sq;
    }
    if magnified {
        let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        sample_srgb_level_4quads(&level, state.mag_filter, u, v, qm, out);
        return true;
    }
    let lod = quad_log2(Lane4::from_f32s(r0, r1, r2, r3))
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias))
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        // `f32::MAX` keeps an infinite rho finite, as the scalar `fast_log2_f32` did.
        .min(Lane4::splat_f32(f32::MAX));
    let (lo, hi, frac) = mip_levels_4(lod, state.mip_filter, max);
    // `lod <= 0` (or a non-finite one) selects the mag filter, as `sample_levels_quad` does.
    let mag_bits = mag_bits_4(lod);
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = uniform_mip_plan(qm, lo, hi, mag_bits, first, low_level, high_level, state);
    if !uniform {
        return sample_2d_mip_srgb_16_divergent(
            levels, state, u, v, qm, lo, hi, mag_bits, frac, out,
        );
    }
    let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    if low_level == high_level {
        sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
        return true;
    }
    let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
    let mut high_out = [Lane16::zero(); 4];
    sample_srgb_level_4quads(&high, only_filter, u, v, qm, &mut high_out);
    blend_level_batches_into(out, &high_out, qm, frac);
    true
}

/// Cold divergent-level arm of [`sample_2d_lod_srgb_16`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_srgb_16_divergent(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    max: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| srgb_u8_level(l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = &high else {
                sample_srgb_u8_level_quad_into(&low, key.0, u.0[q], v.0[q], out, q);
                continue;
            };
            let f = lod_quad_frac(lod.0[q], key.1, state, max as f32);
            let a = srgb_level_quad(&low, key.0, u.0[q], v.0[q]);
            let b = srgb_level_quad(high, key.0, u.0[q], v.0[q]);
            write_lerp_into(out, q, a, b, f);
        }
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
    if qm == 0 {
        return true;
    }
    let max = levels.len().saturating_sub(1);
    // POM and steep-POM fetch at `lod <= 0`: one mag-filtered level-0 kernel for the batch.
    if state.base_level == 0 && state.min_lod <= 0.0 && lod_le_zero(lod, qm) {
        let Some(level) = levels.first().and_then(|l| srgb_u8_level(l, state)) else {
            return false;
        };
        sample_srgb_level_4quads(&level, state.mag_filter, u, v, qm, out);
        return true;
    }
    // A uniform positive integer LOD is one level in every mip mode, so it needs no blend.
    if state.mip_filter != MipFilterMode::None {
        if let Some(idx) = uniform_integer_lod(lod, qm, state, max) {
            let Some(level) = levels.get(idx).and_then(|l| srgb_u8_level(l, state)) else {
                return false;
            };
            sample_srgb_level_4quads(&level, state.min_filter, u, v, qm, out);
            return true;
        }
    }
    let Some((lo, hi, mag_bits)) = lod_plan_4quads(lod, state.mip_filter, state, max, qm) else {
        return false;
    };
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = same_level_plan(
        qm,
        0,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        1,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        2,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        3,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    );
    if !uniform {
        return sample_2d_lod_srgb_16_divergent(
            levels, state, u, v, lod, qm, lo, hi, mag_bits, max, out,
        );
    }
    let Some(low) = levels.get(low_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    if low_level == high_level {
        sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
        return true;
    }
    let Some(high) = levels.get(high_level).and_then(|l| srgb_u8_level(l, state)) else {
        return false;
    };
    sample_srgb_level_4quads(&low, only_filter, u, v, qm, out);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = lod_quad_frac(lod.0[q], low_level, state, max as f32);
        let a = quad_color(out, q);
        srgb_level_quad_into(&high, only_filter, u.0[q], v.0[q], out, q);
        write_lerp_into_self(out, q, a, f);
    }
    true
}
