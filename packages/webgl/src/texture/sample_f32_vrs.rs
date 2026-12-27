// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast F32 bilinear kernels for plain POT repeat/clamp levels: direct `f32x4` texel
//! loads skip the F16 unpack, and every wrap shape runs one generic four-quad loop.

#![cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]

use super::*;

/// Bilinear taps for a plain POT repeat/clamp pair with the wrap kinds chosen at runtime,
/// matching scalar `wrap_coord` bit for bit with separate multiply and subtract.
#[inline(always)]
fn f32_plain_taps_pair(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul(Lane4::splat_f32((x_bound + 1) as f32)).sub(half);
    let y = v.mul(Lane4::splat_f32((y_bound + 1) as f32)).sub(half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Bilinear blend of one pixel's four RGBA texels, within a few ULP of scalar `lerp4`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn f32_bilerp_lane(
    pixels: &[[f32; 4]],
    p00: usize,
    p10: usize,
    p01: usize,
    p11: usize,
    fx: Lane4,
    fy: Lane4,
    last: usize,
) -> Lane4 {
    let c00 = f32_texel_at(pixels, p00, last);
    let c10 = f32_texel_at(pixels, p10, last);
    let top = c10.sub(c00).mul_add(fx, c00);
    let c01 = f32_texel_at(pixels, p01, last);
    let c11 = f32_texel_at(pixels, p11, last);
    let bot = c11.sub(c01).mul_add(fx, c01);
    bot.sub(top).mul_add(fy, top)
}

/// One quad's bilinear F32 color from its resolved axis taps.
#[inline(always)]
fn f32_plain_quad(
    pixels: &[[f32; 4]],
    x: QuadAxis,
    y: QuadAxis,
    w_row: RowWidth,
    last: usize,
) -> [Lane4; 4] {
    let (a, b, c, d) = (
        tap_array(row_offset_taps_w(x.0, y.0, w_row)),
        tap_array(row_offset_taps_w(x.1, y.0, w_row)),
        tap_array(row_offset_taps_w(x.0, y.1, w_row)),
        tap_array(row_offset_taps_w(x.1, y.1, w_row)),
    );
    let lanes = core::array::from_fn(|l| {
        f32_bilerp_lane(
            pixels,
            a[l],
            b[l],
            c[l],
            d[l],
            splat_lane4(x.2, l),
            splat_lane4(y.2, l),
            last,
        )
    });
    Lane4::transpose4(lanes)
}

/// Linear F32 batch for plain POT repeat or clamp wraps; false when a repeat coordinate is
/// past the exact tap range, letting the caller fall back to the scalar-wrap kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_linear_general_4quads(
    pixels: &[[f32; 4]],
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
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            f32_plain_taps_pair(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
        else {
            return false;
        };
        write_quad_into(out, q, f32_plain_quad(pixels, x, y, w_row, last));
    }
    true
}

/// Rows-strip F32 batch: the shared-mid and VRS-row shapes blend the same four taps with
/// the same arithmetic, so they all run the general kernel.
#[cfg(test)]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_linear_rows_4quads(
    pixels: &[[f32; 4]],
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
    sample_f32_linear_general_4quads(
        pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
    )
}

/// Linear F32 batch for plain POT repeat or clamp wraps, with the wrap kinds passed at
/// runtime; false when the level length does not match or a coordinate is past the exact
/// tap range, letting the caller fall back to the scalar-wrap kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_linear_plain_4quads(
    pixels: &[[f32; 4]],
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
    sample_f32_linear_general_4quads(
        pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A POT F32 level with a per-texel, per-channel ramp so every tap differs.
    fn ramp_level(w: u32, h: u32) -> MipLevel {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                for c in 0..4 {
                    let v = ((x as f32) * 0.25 + (y as f32) * 1.5 + (c as f32) * 0.125) * 0.1;
                    data.push(v);
                }
            }
        }
        MipLevel::new(w, h, 1, TexFormat::Rgba32F, TexelData::F32(Rc::new(data)))
    }

    /// The same level with its rows reversed into top-down order and marked `y_flipped`.
    fn flipped_level(src: &MipLevel) -> MipLevel {
        let (w, h) = (src.width as usize, src.height as usize);
        let TexelData::F32(data) = &src.data else {
            panic!("ramp level is F32");
        };
        let mut rows = Vec::with_capacity(data.len());
        for row in (0..h).rev() {
            rows.extend_from_slice(&data[row * w * 4..(row + 1) * w * 4]);
        }
        let mut level = MipLevel::new(
            src.width,
            src.height,
            1,
            src.format,
            TexelData::F32(Rc::new(rows)),
        );
        level.set_y_flipped(true);
        level
    }

    fn quad_lanes(rows: [[f32; 4]; 4]) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_f32s(rows[q][0], rows[q][1], rows[q][2], rows[q][3])
        }))
    }

    fn f32_pixels(level: &MipLevel) -> &[[f32; 4]] {
        let TexelData::F32(data) = &level.data else {
            panic!("ramp level is F32");
        };
        data.as_chunks::<4>().0
    }

    fn flipped_lanes(v: &Lane16) -> Lane16 {
        Lane16(core::array::from_fn(|q| Lane4::splat_f32(1.0).sub(v.0[q])))
    }

    /// Monotone integer key: adjacent floats differ by one, so `abs_diff` counts ULP.
    fn float_key(v: f32) -> i64 {
        let bits = i64::from(v.to_bits() as i32);
        if bits < 0 {
            i64::MIN - bits
        } else {
            bits
        }
    }

    /// Checks one batch against scalar `sample_level`, lane for lane. The SIMD blend fuses
    /// the multiply and add (`mul_add`), so it can sit up to a few ULP from scalar `lerp4`'s
    /// two roundings; tap selection stays exact.
    #[allow(clippy::too_many_arguments)]
    fn assert_batch_matches_scalar(
        level: &MipLevel,
        state: &SamplerState,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        got: &[Lane16; 4],
        label: &str,
    ) {
        let (w, h) = (level.width, level.height);
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let us = u.0[q].to_f32s();
            let vs = v.0[q].to_f32s();
            for l in 0..4 {
                let want = sample_level(level, us[l], vs[l], filter, state.wrap_s, state.wrap_t);
                let got_lane = [
                    got[0].0[q].to_f32s()[l],
                    got[1].0[q].to_f32s()[l],
                    got[2].0[q].to_f32s()[l],
                    got[3].0[q].to_f32s()[l],
                ];
                for c in 0..4 {
                    let (g, wv) = (got_lane[c], want[c]);
                    let ulps = if g.to_bits() == wv.to_bits() || g == wv {
                        0
                    } else {
                        assert!(
                            g.is_finite() && wv.is_finite(),
                            "{label} {w}x{h} q{q} l{l} c{c}: got {g} want {wv}"
                        );
                        float_key(g).abs_diff(float_key(wv))
                    };
                    assert!(
                        ulps <= 4,
                        "{label} {w}x{h} q{q} l{l} c{c}: got {g} want {wv} ({ulps} ULP)"
                    );
                }
            }
        }
    }

    fn states(wrap: WrapMode) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: wrap,
            wrap_t: wrap,
            ..SamplerState::default()
        }
    }

    #[test]
    fn f32_vrs_row_and_general_match_scalar_across_pot_sizes_and_wraps() {
        let u_samples = [
            [
                [0.02, 0.03, 0.04, 0.05],
                [0.5, 0.5, 0.5, 0.5],
                [0.97, 0.98, 0.99, 1.0],
                [0.25, 0.75, 0.125, 0.625],
            ],
            [
                [0.0, 0.0, 0.0, 0.0],
                [1.0, 1.0, 1.0, 1.0],
                [0.5, 0.5, 0.5, 0.5],
                [0.33, 0.33, 0.33, 0.33],
            ],
            [
                [-0.25, 1.25, 0.5, 2.5],
                [0.1, 0.2, 0.3, 0.4],
                [0.9, 0.8, 0.7, 0.6],
                [0.45, 0.55, 0.65, 0.75],
            ],
        ];
        let v_samples = [
            [
                [0.5, 0.5, 0.5, 0.5],
                [0.25, 0.25, 0.25, 0.25],
                [0.75, 0.75, 0.75, 0.75],
                [0.125, 0.125, 0.125, 0.125],
            ],
            [
                [0.05, 0.15, 0.35, 0.65],
                [0.9, 0.4, 0.1, 0.7],
                [0.2, 0.8, 0.3, 0.6],
                [0.45, 0.55, 0.65, 0.75],
            ],
            [
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 0.0, 0.0],
                [0.5, 0.5, 0.5, 0.5],
                [0.33, 0.66, 0.12, 0.87],
            ],
        ];
        for (w, h) in [(4, 4), (8, 4), (4, 8), (16, 16)] {
            let level = ramp_level(w, h);
            for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
                let state = states(wrap);
                for (u_rows, v_rows) in u_samples.iter().zip(v_samples.iter()) {
                    let u = quad_lanes(*u_rows);
                    let v = quad_lanes(*v_rows);
                    // Constant-V quads take the VRS-row kernel; the others take general.
                    let vrs = Lane16(core::array::from_fn(|q| Lane4::splat_f32(v_rows[q][0])));
                    for qm in [0xF, 0x5, 0xA, 0x3, 0x1, 0x8] {
                        let mut got = [Lane16::zero(); 4];
                        assert!(sample_f32_level_4quads(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &v,
                            qm,
                            &mut got
                        ));
                        assert_batch_matches_scalar(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &v,
                            qm,
                            &got,
                            "general",
                        );
                        let mut got_row = [Lane16::zero(); 4];
                        assert!(sample_f32_level_4quads(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &vrs,
                            qm,
                            &mut got_row
                        ));
                        assert_batch_matches_scalar(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &vrs,
                            qm,
                            &got_row,
                            "vrs-row",
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn f32_linear_plain_kernels_handle_same_row_and_same_col_clamps() {
        let level = ramp_level(4, 4);
        let state = states(WrapMode::ClampToEdge);
        // u/v at 0 and 1 clamp both taps to one texel: x0 == x1 and r0 == r1.
        let u = quad_lanes([
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0, 1.0],
        ]);
        let v = quad_lanes([
            [0.0, 0.0, 1.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.5, 0.5, 0.5, 0.5],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        let mut got = [Lane16::zero(); 4];
        assert!(sample_f32_level_4quads(
            &level,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &mut got
        ));
        assert_batch_matches_scalar(
            &level,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &got,
            "clamp edges",
        );
    }

    #[test]
    fn f32_y_flipped_level_matches_gl_oriented_level() {
        let gl = ramp_level(8, 4);
        let flipped = flipped_level(&gl);
        let state = states(WrapMode::ClampToEdge);
        let pairs = [
            (
                [
                    [0.1, 0.2, 0.8, 0.9],
                    [0.05, 0.35, 0.65, 0.95],
                    [0.25, 0.25, 0.75, 0.75],
                    [0.5, 0.5, 0.5, 0.5],
                ],
                [
                    [0.2, 0.2, 0.2, 0.2],
                    [0.8, 0.8, 0.8, 0.8],
                    [0.35, 0.35, 0.35, 0.35],
                    [0.65, 0.65, 0.65, 0.65],
                ],
            ),
            (
                [
                    [0.0, 0.0, 1.0, 1.0],
                    [0.5, 0.5, 0.5, 0.5],
                    [0.33, 0.66, 0.12, 0.87],
                    [0.2, 0.4, 0.6, 0.8],
                ],
                [
                    [0.1, 0.4, 0.7, 0.9],
                    [0.0, 0.5, 0.5, 1.0],
                    [0.6, 0.6, 0.2, 0.2],
                    [0.3, 0.3, 0.3, 0.3],
                ],
            ),
        ];
        for (u_rows, v_rows) in pairs {
            let u = quad_lanes(u_rows);
            let v = quad_lanes(v_rows);
            // The flipped sampler evaluates the level at `1.0 - v`; that coordinate is the
            // scalar reference, so the kernels must match it bit for bit.
            let v_flipped = Lane16(core::array::from_fn(|q| Lane4::splat_f32(1.0).sub(v.0[q])));
            for qm in [0xF, 0x7, 0x2] {
                let mut got = [Lane16::zero(); 4];
                assert!(sample_f32_level_4quads(
                    &flipped,
                    &state,
                    FilterMode::Linear,
                    &u,
                    &v,
                    qm,
                    &mut got
                ));
                assert_batch_matches_scalar(
                    &flipped,
                    &state,
                    FilterMode::Linear,
                    &u,
                    &v_flipped,
                    qm,
                    &got,
                    "y_flipped",
                );
                // Visually identical to the GL-oriented level at `v`, within float rounding
                // from computing `1.0 - v` in f32 before the tap multiply.
                let mut gl_ref = [Lane16::zero(); 4];
                assert!(sample_f32_level_4quads(
                    &gl,
                    &state,
                    FilterMode::Linear,
                    &u,
                    &v,
                    qm,
                    &mut gl_ref
                ));
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        continue;
                    }
                    let got_l = got[0].0[q].to_f32s();
                    let want_l = gl_ref[0].0[q].to_f32s();
                    for l in 0..4 {
                        assert!(
                            (got_l[l] - want_l[l]).abs() <= 1e-5,
                            "y_flipped q{q} l{l}: {} vs {}",
                            got_l[l],
                            want_l[l]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn f32_npot_linear_still_matches_scalar_via_scalar_wrap_kernel() {
        let level = ramp_level(3, 5);
        let state = states(WrapMode::Repeat);
        let u = quad_lanes([
            [0.1, 0.4, 0.8, 0.95],
            [0.0, 0.3, 0.6, 0.9],
            [0.2, 0.2, 0.2, 0.2],
            [0.7, 0.1, 0.9, 0.3],
        ]);
        let v = quad_lanes([
            [0.2, 0.2, 0.2, 0.2],
            [0.6, 0.6, 0.6, 0.6],
            [0.4, 0.7, 0.1, 0.9],
            [0.0, 0.5, 1.0, 0.25],
        ]);
        let mut got = [Lane16::zero(); 4];
        assert!(sample_f32_level_4quads(
            &level,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &mut got
        ));
        assert_batch_matches_scalar(
            &level,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0xF,
            &got,
            "npot",
        );
    }

    /// Non-finite and huge active coordinates reject both plain kernels; inactive quads are
    /// skipped, so a bad coordinate there leaves active quads matching scalar bit for bit.
    #[test]
    fn f32_plain_kernels_reject_bad_coords_and_skip_inactive_quads() {
        let level = ramp_level(8, 4);
        let (w, h) = (level.width as usize, level.height as usize);
        let TexelData::F32(data) = &level.data else {
            panic!("ramp level is F32");
        };
        let pixels = data.as_chunks::<4>().0;
        let (xb, yb) = ((w - 1) as i32, (h - 1) as i32);
        let good_u = quad_lanes([[0.25, 0.5, 0.75, 0.125]; 4]);
        let const_v = quad_lanes([[0.5, 0.5, 0.5, 0.5]; 4]);
        let mut mixed_rows = [[0.5; 4]; 4];
        mixed_rows[2] = [0.25, 0.5, 0.75, 0.125];
        let mixed_v = quad_lanes(mixed_rows);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e12, -1e12] {
            let mut bad_rows = [[0.25, 0.5, 0.75, 0.125]; 4];
            bad_rows[0] = [bad, 0.25, 0.5, 0.75];
            let bad_u = quad_lanes(bad_rows);
            let bad_v = quad_lanes([
                [bad, 0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5, 0.5],
                [0.5, 0.5, 0.5, 0.5],
            ]);
            for (repeat, wrap) in [(false, WrapMode::ClampToEdge), (true, WrapMode::Repeat)] {
                let state = states(wrap);
                for qm in [0x1u8, 0xF] {
                    let mut out = [Lane16::zero(); 4];
                    assert!(!sample_f32_linear_plain_4quads(
                        pixels, w, h, xb, yb, repeat, repeat, &bad_u, &const_v, qm, &mut out
                    ));
                    let mut out = [Lane16::zero(); 4];
                    assert!(!sample_f32_linear_plain_4quads(
                        pixels, w, h, xb, yb, repeat, repeat, &good_u, &bad_v, qm, &mut out
                    ));
                    let mut out = [Lane16::zero(); 4];
                    assert!(!sample_f32_level_4quads(
                        &level,
                        &state,
                        FilterMode::Linear,
                        &bad_u,
                        &const_v,
                        qm,
                        &mut out
                    ));
                }
                // Inactive quad 0 holds the bad coordinate: active quads still match scalar.
                for (v, label) in [(const_v, "vrs-row"), (mixed_v, "general")] {
                    let mut out = [Lane16::zero(); 4];
                    assert!(sample_f32_linear_plain_4quads(
                        pixels, w, h, xb, yb, repeat, repeat, &bad_u, &v, 0xC, &mut out
                    ));
                    assert_batch_matches_scalar(
                        &level,
                        &state,
                        FilterMode::Linear,
                        &bad_u,
                        &v,
                        0xC,
                        &out,
                        label,
                    );
                }
            }
        }
    }

    /// Constant-V VRS row batches on 1x1, odd clamp, large and POT levels match scalar
    /// for edge coordinates and fall back bit-exactly on non-finite V values.
    #[test]
    fn f32_vrs_row_matches_scalar_across_unit_odd_and_large_levels() {
        let u = quad_lanes([
            [0.0, 0.5, 1.0, -0.25],
            [0.25, 0.75, 0.125, 0.625],
            [1.25, -1.5, 0.02, 0.99],
            [0.33, 0.66, 0.01, 0.5],
        ]);
        let v_rows = [
            [0.0, 1.0, -0.25, 1.25],
            [0.5, 0.5, 0.5, 0.5],
            [f32::NAN, 0.25, 0.75, f32::INFINITY],
            [1e12, -1e12, 0.125, 0.875],
        ];
        for &(w, h) in &[(1u32, 1u32), (3, 5), (17, 9), (257, 129), (8, 4)] {
            let level = ramp_level(w, h);
            for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
                if wrap == WrapMode::Repeat && !(w.is_power_of_two() && h.is_power_of_two()) {
                    continue;
                }
                let state = states(wrap);
                for rows in v_rows {
                    let vrs = quad_lanes(rows.map(|v| [v; 4]));
                    for qm in [0xF, 0x5, 0xC] {
                        let expect_fast = (0..4).all(|q| {
                            qm & (1 << q) == 0
                                || (rows[q].is_finite()
                                    && (rows[q] * h as f32 - 0.5).floor().abs() < 1e9)
                        });
                        let mut got = [Lane16::zero(); 4];
                        let fast = sample_f32_level_4quads(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &vrs,
                            qm,
                            &mut got,
                        );
                        assert_eq!(fast, expect_fast, "vrs row fast-path match");
                        if fast {
                            assert_batch_matches_scalar(
                                &level,
                                &state,
                                FilterMode::Linear,
                                &u,
                                &vrs,
                                qm,
                                &got,
                                "vrs row dims",
                            );
                        }
                    }
                }
            }
        }
    }

    /// The two-row strip kernel and the optimized general kernel match scalar `sample_level`
    /// within a few ULP across wraps, POT sizes, partial masks and y-flipped levels; non-uniform
    /// V vectors stay on the general path as a negative control.
    #[test]
    fn f32_rows_strip_and_general_paths_match_scalar_within_ulps() {
        let u = quad_lanes([
            [0.02, 0.03, 0.04, 0.05],
            [0.5, 0.25, 0.75, 0.125],
            [0.97, 0.98, 0.99, 1.0],
            [0.33, 0.66, 0.01, 0.5],
        ]);
        let strip_vs = [
            quad_lanes([[0.25, 0.25, 0.75, 0.75]; 4]),
            quad_lanes([[0.0, 0.0, 1.0, 1.0]; 4]),
            quad_lanes([[0.875, 0.875, 0.125, 0.125]; 4]),
        ];
        let general_vs = [
            quad_lanes([
                [0.25, 0.25, 0.75, 0.75],
                [0.25, 0.25, 0.75, 0.75],
                [0.25, 0.25, 0.75, 0.75],
                [0.2, 0.2, 0.8, 0.8],
            ]),
            quad_lanes([
                [0.05, 0.15, 0.35, 0.65],
                [0.9, 0.4, 0.1, 0.7],
                [0.2, 0.8, 0.3, 0.6],
                [0.45, 0.55, 0.65, 0.75],
            ]),
        ];
        for &(w, h) in &[(4u32, 4u32), (8, 4), (4, 8), (16, 16)] {
            let level = ramp_level(w, h);
            let flipped = flipped_level(&level);
            for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
                let state = states(wrap);
                let repeat = wrap == WrapMode::Repeat;
                for qm in [0xFu8, 0xC] {
                    for v in &strip_vs {
                        assert!(v_rows_uniform(v) && !v_quads_constant(v, qm));
                        for (src_level, is_flipped) in [(&level, false), (&flipped, true)] {
                            let kernel_v = if is_flipped { flipped_lanes(v) } else { *v };
                            let mut got = [Lane16::zero(); 4];
                            assert!(sample_f32_level_4quads(
                                src_level,
                                &state,
                                FilterMode::Linear,
                                &u,
                                v,
                                qm,
                                &mut got
                            ));
                            assert_batch_matches_scalar(
                                src_level,
                                &state,
                                FilterMode::Linear,
                                &u,
                                &kernel_v,
                                qm,
                                &got,
                                "rows-strip",
                            );
                            let mut direct = [Lane16::zero(); 4];
                            assert!(sample_f32_linear_rows_4quads(
                                f32_pixels(src_level),
                                w as usize,
                                (w - 1) as i32,
                                (h - 1) as i32,
                                repeat,
                                repeat,
                                &u,
                                &kernel_v,
                                qm,
                                &mut direct,
                            ));
                            for c in 0..4 {
                                for q in 0..4 {
                                    assert_eq!(
                                        direct[c].0[q].to_bits(),
                                        got[c].0[q].to_bits(),
                                        "rows direct {w}x{h} q{q} c{c}"
                                    );
                                }
                            }
                        }
                    }
                    for v in &general_vs {
                        assert!(!v_rows_uniform(v) && !v_quads_constant(v, qm));
                        for (src_level, is_flipped) in [(&level, false), (&flipped, true)] {
                            let kernel_v = if is_flipped { flipped_lanes(v) } else { *v };
                            let mut got = [Lane16::zero(); 4];
                            assert!(sample_f32_level_4quads(
                                src_level,
                                &state,
                                FilterMode::Linear,
                                &u,
                                v,
                                qm,
                                &mut got
                            ));
                            assert_batch_matches_scalar(
                                src_level,
                                &state,
                                FilterMode::Linear,
                                &u,
                                &kernel_v,
                                qm,
                                &got,
                                "general",
                            );
                            let mut direct = [Lane16::zero(); 4];
                            let pixels = f32_pixels(src_level);
                            assert!(sample_f32_linear_general_4quads(
                                pixels,
                                w as usize,
                                (w - 1) as i32,
                                (h - 1) as i32,
                                repeat,
                                repeat,
                                &u,
                                &kernel_v,
                                qm,
                                &mut direct,
                            ));
                            for c in 0..4 {
                                for q in 0..4 {
                                    assert_eq!(
                                        direct[c].0[q].to_bits(),
                                        got[c].0[q].to_bits(),
                                        "general direct {w}x{h} q{q} c{c}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Column-aligned quads with a shared middle row take the 12-load fast path and stay
    /// within a few ULP of the scalar kernel; the unaligned U row is the negative control.
    #[test]
    fn f32_rows_shared_mid_matches_scalar_within_ulps() {
        let aligned = quad_lanes([
            [0.02, 0.03, 0.02, 0.03],
            [0.5, 0.25, 0.5, 0.25],
            [0.97, 0.98, 0.97, 0.98],
            [0.33, 0.66, 0.33, 0.66],
        ]);
        let unaligned = quad_lanes([
            [0.02, 0.03, 0.04, 0.05],
            [0.5, 0.25, 0.75, 0.125],
            [0.97, 0.98, 0.99, 1.0],
            [0.33, 0.66, 0.01, 0.5],
        ]);
        let v = quad_lanes([
            [0.25, 0.25, 0.5, 0.5],
            [0.25, 0.25, 0.5, 0.5],
            [0.25, 0.25, 0.5, 0.5],
            [0.25, 0.25, 0.5, 0.5],
        ]);
        for &(w, h) in &[(4u32, 4u32), (16, 16)] {
            let level = ramp_level(w, h);
            for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
                let state = states(wrap);
                let repeat = wrap == WrapMode::Repeat;
                for (u, label) in [(aligned, "shared-mid"), (unaligned, "unaligned")] {
                    for qm in [0xFu8, 0xC] {
                        let mut got = [Lane16::zero(); 4];
                        assert!(sample_f32_level_4quads(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &v,
                            qm,
                            &mut got
                        ));
                        assert_batch_matches_scalar(
                            &level,
                            &state,
                            FilterMode::Linear,
                            &u,
                            &v,
                            qm,
                            &got,
                            label,
                        );
                        let mut direct = [Lane16::zero(); 4];
                        assert!(sample_f32_linear_rows_4quads(
                            f32_pixels(&level),
                            w as usize,
                            (w - 1) as i32,
                            (h - 1) as i32,
                            repeat,
                            repeat,
                            &u,
                            &v,
                            qm,
                            &mut direct,
                        ));
                        for c in 0..4 {
                            for q in 0..4 {
                                assert_eq!(direct[c].0[q].to_bits(), got[c].0[q].to_bits());
                            }
                        }
                    }
                }
            }
        }
    }
}
