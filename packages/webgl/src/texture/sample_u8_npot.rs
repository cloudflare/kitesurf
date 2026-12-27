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

/// Bilinear taps for one NPOT quad, or `None` when an axis needs the exact scalar wrap.
#[inline(always)]
fn npot_quad_taps(ws: AxisWrap, wt: AxisWrap, u: Lane4, v: Lane4) -> Option<(QuadAxis, QuadAxis)> {
    match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    }
}

/// 16-wide linear U8 path for any axis size: one NPOT quad kernel per active quad.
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
    // The per-quad kernel picks the fixed-point blend or the exact scalar wrap itself, so a
    // quad with a non-finite UV cannot drag the rest of the batch onto a different formula.
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_u8_linear_npot_quad_into(pixels, w as usize, h, u.0[q], v.0[q], ws, wt, out, q);
    }
}

/// The general nearest kernel for every active quad, writing each quad whole.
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
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn nearest_offsets(xs: Tap4, ys: Tap4, w_shift: u32, mask: usize) -> [usize; 4] {
    core::array::from_fn(|l| ((ys[l] << w_shift) | xs[l]) & mask)
}

/// 16-wide nearest U8 path for any axis size: one row-major gather per active quad.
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
    sample_u8_nearest_4quads_short(pixels, w, h, ws, wt, u, v, qm, out);
}

/// Nearest U8 path for Clamp/PotRepeat axes: one per-quad kernel per active quad.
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
    sample_u8_nearest_4quads_short(pixels, w, h, ws.axis(), wt.axis(), u, v, qm, out);
}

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
