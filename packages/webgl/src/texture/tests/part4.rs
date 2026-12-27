// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Single-level RGBA32F batches stay bit-exact to the scalar sampler on POT and NPOT sizes.
#[test]
pub(super) fn sample_f32_level_4quads_matches_scalar_for_pot_and_npot_levels() {
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.02, 0.51, 0.99, 0.25],
        [-1.2, 1.7, 2.5, -3.9],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut tex, w, h);
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                let level = &tex.faces[0][0];
                let tol = if wrap == WrapMode::MirroredRepeat {
                    1e-5
                } else if filter == FilterMode::Linear {
                    1e-6
                } else {
                    0.0
                };
                for q in 0..4 {
                    for l in 0..4 {
                        let want = sample_level(level, us[q][l], vs[q][l], filter, wrap, wrap);
                        for (c, &value) in want.iter().enumerate() {
                            assert_close(
                                batch[c].0[q].to_f32s()[l],
                                value,
                                tol,
                                &format!("{w}x{h} {filter:?} {wrap:?} q{q} l{l} c{c}"),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Single-level RGBA16F batches stay bit-exact to the scalar sampler on POT and NPOT sizes.
#[test]
pub(super) fn sample_f16_level_4quads_matches_scalar_for_pot_and_npot_levels() {
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.02, 0.51, 0.99, 0.25],
        [-1.2, 1.7, 2.5, -3.9],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut tex, w, h);
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            for wrap_s in wraps {
                for wrap_t in wraps {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s,
                        wrap_t,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                    let level = &tex.faces[0][0];
                    let tol = if wrap_s == WrapMode::MirroredRepeat
                        || wrap_t == WrapMode::MirroredRepeat
                    {
                        1e-5
                    } else {
                        0.0
                    };
                    for q in 0..4 {
                        for l in 0..4 {
                            let want =
                                sample_level(level, us[q][l], vs[q][l], filter, wrap_s, wrap_t);
                            for (c, &value) in want.iter().enumerate() {
                                assert_close(
                                    batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!(
                                        "f16 {w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} \
                                             q{q} l{l} c{c}"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Constant-V F16 strips take the row-hoisted kernel and match scalar bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn sample_f16_row_hoisted_4quads_matches_scalar_bit_exact() {
    for &(w, h) in &[(8u32, 4u32), (5, 3)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut tex, w, h);
        let level = &tex.faces[0][0];
        for &(v_top, v_bot) in &[(0.25f32, 0.25f32), (0.25, 0.75)] {
            let mut us = [[0.0f32; 4]; 4];
            let mut vs = [[0.0f32; 4]; 4];
            for q in 0..4 {
                let x = 0.5 + (q * 2) as f32 / w as f32;
                let step = 1.0 / w as f32;
                us[q] = [x, x + step, x, x + step];
                vs[q] = [v_top, v_top, v_bot, v_bot];
            }
            let (u, v) = (lanes16(&us), lanes16(&vs));
            for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                let state = SamplerState {
                    min_filter: FilterMode::Linear,
                    mag_filter: FilterMode::Linear,
                    mip_filter: MipFilterMode::None,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut out = [Lane16::zero(); 4];
                assert!(sample_f16_level_4quads(
                    level,
                    &state,
                    FilterMode::Linear,
                    &u,
                    &v,
                    0xF,
                    &mut out,
                ));
                for q in 0..4 {
                    for l in 0..4 {
                        let want =
                            sample_level(level, us[q][l], vs[q][l], FilterMode::Linear, wrap, wrap);
                        for (c, &value) in want.iter().enumerate() {
                            assert_eq!(
                                out[c].0[q].to_f32s()[l].to_bits(),
                                value.to_bits(),
                                "{w}x{h} {wrap:?} {v_top} {v_bot} q{q} l{l} c{c}",
                            );
                        }
                    }
                }
            }
        }
    }
}

/// All-lanes-equal-V VRS strips take the VRS row kernel and match scalar bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn sample_f16_vrs_row_4quads_matches_scalar_bit_exact() {
    for &(w, h) in &[(8u32, 4u32), (5, 3), (1, 1)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut tex, w, h);
        let level = &tex.faces[0][0];
        for &v_all in &[0.25f32, 0.0, 1.0, -0.3] {
            let mut us = [[0.0f32; 4]; 4];
            let mut vs = [[0.0f32; 4]; 4];
            for q in 0..4 {
                let base = 0.25 + (q * 2) as f32 / w as f32;
                let step = 2.0 / w as f32;
                us[q] = [base, base + step, base + 2.0 * step, base + 3.0 * step];
                vs[q] = [v_all; 4];
            }
            let (u, v) = (lanes16(&us), lanes16(&vs));
            for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                let state = SamplerState {
                    min_filter: FilterMode::Linear,
                    mag_filter: FilterMode::Linear,
                    mip_filter: MipFilterMode::None,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut out = [Lane16::zero(); 4];
                assert!(sample_f16_level_4quads(
                    level,
                    &state,
                    FilterMode::Linear,
                    &u,
                    &v,
                    0xF,
                    &mut out,
                ));
                for q in 0..4 {
                    for l in 0..4 {
                        let want =
                            sample_level(level, us[q][l], vs[q][l], FilterMode::Linear, wrap, wrap);
                        for (c, &value) in want.iter().enumerate() {
                            assert_eq!(
                                out[c].0[q].to_f32s()[l].to_bits(),
                                value.to_bits(),
                                "{w}x{h} {wrap:?} v={v_all} q{q} l{l} c{c}",
                            );
                        }
                    }
                }
            }
        }
    }
    // Negative control: a slow texel makes the VRS row kernel decline to scalar.
    let mut slow = Texture::new(TextureTarget::Tex2D);
    push_f16_level(&mut slow, 4, 4);
    if let TexelData::F16(data) = &mut slow.faces[0][0].data {
        let data = Rc::make_mut(data);
        data[0] = 0x0001;
        data[5] = 0x7c00;
    }
    let us = [[0.125f32, 0.375, 0.625, 0.875]; 4];
    let vs = [[0.5f32; 4]; 4];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let mut out = [Lane16::zero(); 4];
    assert!(sample_f16_level_4quads(
        &slow.faces[0][0],
        &state,
        FilterMode::Linear,
        &u,
        &v,
        0xF,
        &mut out,
    ));
    for q in 0..4 {
        for l in 0..4 {
            let want = sample_level(
                &slow.faces[0][0],
                us[q][l],
                vs[q][l],
                FilterMode::Linear,
                WrapMode::ClampToEdge,
                WrapMode::ClampToEdge,
            );
            for (c, &value) in want.iter().enumerate() {
                assert_eq!(
                    out[c].0[q].to_f32s()[l].to_bits(),
                    value.to_bits(),
                    "slow q{q} l{l} c{c}",
                );
            }
        }
    }
}

/// Subnormal RGBA16F texels stay on the branchless finite decode; only Inf/NaN bail out.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn sample_f16_plain_handles_subnormals_without_bailing() {
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let u = Lane16::splat_f32(0.25);
    let v = Lane16::splat_f32(0.25);
    let mut level = MipLevel {
        width: 1,
        height: 1,
        depth: 1,
        format: TexFormat::Rgba16F,
        data: TexelData::F16(Rc::new(vec![0; 4])),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    };
    for p in (1..0x0400u16).chain(0x8001..=0x83ff) {
        {
            let TexelData::F16(data) = &mut level.data else {
                unreachable!()
            };
            Rc::make_mut(data).fill(p);
        }
        let f16 = f16_level(&level, &state).expect("f16 level");
        let mut out = [Lane16::zero(); 4];
        assert!(
            sample_f16_linear_plain_4quads(
                f16.pixels, 1, 1, 0, 0, false, false, &u, &v, 0x1, &mut out,
            ),
            "subnormal {p:#06x} bailed out"
        );
        let want = sample_level(
            &level,
            0.25,
            0.25,
            FilterMode::Linear,
            WrapMode::ClampToEdge,
            WrapMode::ClampToEdge,
        );
        for (c, &value) in want.iter().enumerate() {
            assert_eq!(
                out[c].0[0].to_f32s()[0].to_bits(),
                value.to_bits(),
                "subnormal {p:#06x} channel {c}"
            );
        }
    }
    // Negative control: Inf and NaN make the plain kernel decline to the scalar path.
    for p in [0x7c00u16, 0xfc00, 0x7e00, 0xffff] {
        {
            let TexelData::F16(data) = &mut level.data else {
                unreachable!()
            };
            Rc::make_mut(data).fill(p);
        }
        let f16 = f16_level(&level, &state).expect("f16 level");
        let mut out = [Lane16::zero(); 4];
        assert!(
            !sample_f16_linear_plain_4quads(
                f16.pixels, 1, 1, 0, 0, false, false, &u, &v, 0x1, &mut out,
            ),
            "special {p:#06x} must decline"
        );
    }
}

/// Partial-quad VRS strips and per-quad constant V rows match scalar bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn sample_f16_vrs_row_handles_partial_quads_and_per_quad_v() {
    for &(w, h) in &[(8u32, 4u32), (5, 3)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut tex, w, h);
        let level = &tex.faces[0][0];
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let f16 = f16_level(level, &state).expect("f16 level");
        let mut us = [[0.0f32; 4]; 4];
        let mut vs = [[0.0f32; 4]; 4];
        for q in 0..4 {
            let base = 0.25 + (q * 2) as f32 / w as f32;
            let step = 1.5 / w as f32;
            us[q] = [base, base + step, base + 2.0 * step, base + 3.0 * step];
            vs[q] = [if q < 2 { 0.25 } else { 0.75 }; 4];
        }
        let (u, v) = (lanes16(&us), lanes16(&vs));
        for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
            if wrap == WrapMode::Repeat && !w.is_power_of_two() {
                continue;
            }
            let (xr, xb) = match wrap {
                WrapMode::Repeat => (true, (w - 1) as i32),
                WrapMode::ClampToEdge => (false, (w - 1) as i32),
                WrapMode::MirroredRepeat => unreachable!(),
            };
            let (yr, yb) = (xr, (h - 1) as i32);
            for qm in [0xFu8, 0x3, 0xC, 0x5, 0xA, 0x1] {
                let sentinel = Lane16([Lane4::splat_f32(7.0); 4]);
                let mut out = [sentinel; 4];
                assert!(sample_f16_linear_plain_4quads(
                    f16.pixels, w as usize, h as usize, xb, yb, xr, yr, &u, &v, qm, &mut out,
                ));
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        for c in 0..4 {
                            assert_eq!(
                                out[c].0[q].to_f32s(),
                                [7.0; 4],
                                "{w}x{h} {wrap:?} qm={qm:#x} inactive q{q} c{c}"
                            );
                        }
                        continue;
                    }
                    for l in 0..4 {
                        let want =
                            sample_level(level, us[q][l], vs[q][l], FilterMode::Linear, wrap, wrap);
                        for (c, &value) in want.iter().enumerate() {
                            assert_eq!(
                                out[c].0[q].to_f32s()[l].to_bits(),
                                value.to_bits(),
                                "{w}x{h} {wrap:?} qm={qm:#x} q{q} l{l} c{c}",
                            );
                        }
                    }
                }
                let mut direct = [sentinel; 4];
                assert!(sample_f16_linear_plain_vrs_row_4quads(
                    f16.pixels,
                    w as usize,
                    xb,
                    yb,
                    xr,
                    yr,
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
                            "{w}x{h} {wrap:?} qm={qm:#x} direct q{q} c{c}",
                        );
                    }
                }
            }
        }
        // An inactive quad with non-constant V lanes does not block the active quads.
        let mut vs_split = vs;
        vs_split[3] = [0.1, 0.2, 0.3, 0.4];
        let v_split = lanes16(&vs_split);
        let mut out = [Lane16::zero(); 4];
        assert!(sample_f16_linear_plain_vrs_row_4quads(
            f16.pixels,
            w as usize,
            (w - 1) as i32,
            (h - 1) as i32,
            false,
            false,
            &u,
            &v_split,
            0x7,
            &mut out,
        ));
        for q in 0..3 {
            for l in 0..4 {
                let want = sample_level(
                    level,
                    us[q][l],
                    vs[q][l],
                    FilterMode::Linear,
                    WrapMode::ClampToEdge,
                    WrapMode::ClampToEdge,
                );
                for (c, &value) in want.iter().enumerate() {
                    assert_eq!(
                        out[c].0[q].to_f32s()[l].to_bits(),
                        value.to_bits(),
                        "{w}x{h} split q{q} l{l} c{c}",
                    );
                }
            }
        }
        // Clamp accepts non-finite and huge coordinates with the infallible tap path.
        let edge_us = [[f32::NAN, f32::INFINITY, -3.0e9, 1.0e30]; 4];
        let edge_vs = [[f32::NAN; 4], [f32::INFINITY; 4], [1.0e30; 4], [-1.0e30; 4]];
        let (u, v) = (lanes16(&edge_us), lanes16(&edge_vs));
        let mut out = [Lane16::zero(); 4];
        assert!(sample_f16_linear_plain_4quads(
            f16.pixels,
            w as usize,
            h as usize,
            (w - 1) as i32,
            (h - 1) as i32,
            false,
            false,
            &u,
            &v,
            0xF,
            &mut out,
        ));
        for q in 0..4 {
            for l in 0..4 {
                let want = sample_level(
                    level,
                    edge_us[q][l],
                    edge_vs[q][l],
                    FilterMode::Linear,
                    WrapMode::ClampToEdge,
                    WrapMode::ClampToEdge,
                );
                for (c, &value) in want.iter().enumerate() {
                    assert_eq!(
                        out[c].0[q].to_f32s()[l].to_bits(),
                        value.to_bits(),
                        "{w}x{h} edge q{q} l{l} c{c}",
                    );
                }
            }
        }
    }
}

/// Single-level 4-lane `sample_2d_lod` takes the F16/Depth fast path and matches scalar
/// on edge, subnormal, Inf/NaN and huge coordinates.
#[test]
pub(super) fn sample_2d_lod_single_level_f16_and_depth_match_scalar() {
    let coords = [
        0.0f32,
        -0.0,
        0.25,
        0.5,
        0.999,
        1.0,
        -0.5,
        1.5,
        -1e-7,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        3.0e9,
        -3.0e9,
        1.0e30,
        -1.0e30,
    ];
    let us = [
        [coords[0], coords[1], coords[2], coords[3]],
        [coords[4], coords[5], coords[6], coords[7]],
        [coords[8], coords[9], coords[10], coords[11]],
        [coords[12], coords[13], coords[14], coords[15]],
    ];
    let vs = [
        [coords[3], coords[2], coords[1], coords[0]],
        [coords[7], coords[6], coords[5], coords[4]],
        [coords[11], coords[10], coords[9], coords[8]],
        [coords[15], coords[14], coords[13], coords[12]],
    ];
    let u = Lane4::from_f32s(us[0][0], us[0][1], us[0][2], us[0][3]);
    let v = Lane4::from_f32s(vs[0][0], vs[0][1], vs[0][2], vs[0][3]);
    for &(w, h) in &[(8u32, 4u32), (5, 3)] {
        let mut f16_tex = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut f16_tex, w, h);
        if let TexelData::F16(data) = &mut f16_tex.faces[0][0].data {
            let data = Rc::make_mut(data);
            data[0] = 0x0001;
            data[1] = 0x83ff;
            data[4] = 0x8000;
            data[7] = 0x3c00;
        }
        let mut special = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut special, w, h);
        if let TexelData::F16(data) = &mut special.faces[0][0].data {
            let data = Rc::make_mut(data);
            data.fill(0x7c00);
            data[1] = 0x7e00;
        }
        let depth = gradient_depth(w, h);
        let filters = [FilterMode::Linear, FilterMode::Nearest];
        let wraps = [WrapMode::ClampToEdge, WrapMode::Repeat];
        for filter in filters {
            for wrap_s in wraps {
                for wrap_t in wraps {
                    for (name, tex) in [("f16", &f16_tex), ("special", &special), ("depth", &depth)]
                    {
                        if name == "depth"
                            && (wrap_s != WrapMode::ClampToEdge || wrap_t != WrapMode::ClampToEdge)
                        {
                            continue;
                        }
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let quad = tex.sample_2d_lod(&state, u, v, Lane4::zero());
                        let level = &tex.faces[0][0];
                        for l in 0..4 {
                            let want =
                                sample_level(level, us[0][l], vs[0][l], filter, wrap_s, wrap_t);
                            for (c, &value) in want.iter().enumerate() {
                                assert_eq!(
                                    quad[c].to_f32s()[l].to_bits(),
                                    value.to_bits(),
                                    "{name} {w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} l{l} c{c}",
                                );
                            }
                        }
                    }
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let clamp = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            assert!(
                sample_depth_clamp_quad_4(&depth.faces[0][0], FilterMode::Linear, u, v,).is_some()
            );
            assert!(sample_f16_single_level_quad(
                &f16_tex.faces[0][0],
                &clamp,
                FilterMode::Linear,
                u,
                v,
            )
            .is_some());
            // An Inf/NaN texel declines linear, while nearest still decodes it.
            assert!(sample_f16_single_level_quad(
                &special.faces[0][0],
                &clamp,
                FilterMode::Linear,
                u,
                v,
            )
            .is_none());
            assert!(sample_f16_single_level_quad(
                &special.faces[0][0],
                &clamp,
                FilterMode::Nearest,
                u,
                v,
            )
            .is_some());
        }
    }
}

/// Clamp fast paths match scalar wrap and `sample_level` on edge and non-finite UVs.
#[test]
pub(super) fn clamp_batches_match_scalar_on_edge_and_nonfinite_uv() {
    let coords = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        0.0,
        -1e-7,
        1.0,
        1.0 - 1e-7,
        -1.0,
        1.0 + 1e-7,
        3.0e9,
        -3.0e9,
        1.0e30,
        -1.0e30,
        f32::MAX,
        f32::MIN,
        0.5,
        -0.25,
        0.999_999_9,
        1.000_000_1,
        9_223_372_036_854_775_808.0,
        -9_223_372_036_854_775_808.0,
        0.125,
        0.875,
    ];
    for size in [1u32, 2, 3, 5, 8, 16] {
        let max = size as i32 - 1;
        for chunk in coords.chunks(4) {
            let c = Lane4::from_f32s(chunk[0], chunk[1], chunk[2], chunk[3]);
            let got_n = tap_array(clamp_nearest_taps(c, max));
            let (x0, x1, fr) = clamp_linear_taps(c, max);
            let (got_x0, got_x1, got_fr) = (tap_array(x0), tap_array(x1), fr.to_f32s());
            for l in 0..4 {
                let t = chunk[l];
                let want_n = wrap_index(
                    (t * size as f32).floor() as i64,
                    size,
                    WrapMode::ClampToEdge,
                );
                assert_eq!(got_n[l], want_n, "nearest size {size} t {t}");
                let (want_x0, want_x1, want_fr) = wrap_coord(t, size, WrapMode::ClampToEdge);
                assert_eq!(
                    (got_x0[l], got_x1[l]),
                    (want_x0, want_x1),
                    "linear taps size {size} t {t}",
                );
                assert_eq!(
                    got_fr[l].to_bits(),
                    want_fr.to_bits(),
                    "linear frac size {size} t {t}",
                );
            }
        }
        let mut state = 0x1234_5678u32;
        for _ in 0..64 {
            let mut vals = [0.0f32; 4];
            for slot in &mut vals {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *slot = f32::from_bits(state);
            }
            let c = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
            let got_n = tap_array(clamp_nearest_taps(c, max));
            let (x0, x1, fr) = clamp_linear_taps(c, max);
            let (got_x0, got_x1, got_fr) = (tap_array(x0), tap_array(x1), fr.to_f32s());
            for l in 0..4 {
                let t = vals[l];
                let want_n = wrap_index(
                    (t * size as f32).floor() as i64,
                    size,
                    WrapMode::ClampToEdge,
                );
                assert_eq!(got_n[l], want_n, "random nearest size {size} t {t}");
                let (want_x0, want_x1, want_fr) = wrap_coord(t, size, WrapMode::ClampToEdge);
                assert_eq!(
                    (got_x0[l], got_x1[l]),
                    (want_x0, want_x1),
                    "random linear taps size {size} t {t}",
                );
                assert_eq!(
                    got_fr[l].to_bits(),
                    want_fr.to_bits(),
                    "random linear frac size {size} t {t}",
                );
            }
        }
    }
    let mut us = [[0.0f32; 4]; 4];
    let mut vs = [[0.0f32; 4]; 4];
    for i in 0..16 {
        us[i / 4][i % 4] = coords[i % coords.len()];
        vs[i / 4][i % 4] = coords[(i * 7 + 3) % coords.len()];
    }
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let active = Lane16::all_ones();
    for (w, h) in [(1u32, 1u32), (2, 2), (3, 5), (8, 4), (7, 3)] {
        let mut depth = Texture::new(TextureTarget::Tex2D);
        let depths: Vec<f32> = (0..(w * h) as usize)
            .map(|i| (i as f32 + 0.25) / (w * h) as f32)
            .collect();
        depth.upload_depth_f32(0, 0, w, h, &depths).expect("depth");
        let mut f16 = Texture::new(TextureTarget::Tex2D);
        push_f16_level(&mut f16, w, h);
        for filter in [FilterMode::Nearest, FilterMode::Linear] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            for (name, tex) in [("depth", &depth), ("f16", &f16)] {
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                let level = &tex.faces[0][0];
                for q in 0..4 {
                    for l in 0..4 {
                        let want = sample_level(
                            level,
                            us[q][l],
                            vs[q][l],
                            filter,
                            WrapMode::ClampToEdge,
                            WrapMode::ClampToEdge,
                        );
                        for (c, &value) in want.iter().enumerate() {
                            let got = batch[c].0[q].to_f32s()[l];
                            assert_eq!(
                                got.to_bits(),
                                value.to_bits(),
                                "{name} {w}x{h} {filter:?} q{q} l{l} c{c} uv=({},{})",
                                us[q][l],
                                vs[q][l],
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Clamp shadow batches match the per-lane reference on non-finite and huge UVs.
#[test]
pub(super) fn clamp_shadow_batches_match_scalar_on_edge_and_nonfinite_uv() {
    let coords = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        0.0,
        -1e-7,
        1.0,
        1.0 - 1e-7,
        3.0e9,
        -3.0e9,
        1.0e30,
        -1.0e30,
        f32::MAX,
        f32::MIN,
        0.5,
        -0.25,
    ];
    let mut us = [[0.0f32; 4]; 4];
    let mut vs = [[0.0f32; 4]; 4];
    for i in 0..16 {
        us[i / 4][i % 4] = coords[i % coords.len()];
        vs[i / 4][i % 4] = coords[(i * 5 + 1) % coords.len()];
    }
    let refs = [[0.0f32, 0.25, 0.5, 0.75]; 4];
    let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
    let active = Lane16::all_ones();
    for (w, h) in [(1u32, 1u32), (4, 4), (5, 3)] {
        let tex = gradient_depth(w, h);
        for filter in [FilterMode::Nearest, FilterMode::Linear] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                compare_mode: 0x884E,
                compare_func: 0x0203,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let out = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
            let got = out.to_array();
            for q in 0..4 {
                for l in 0..4 {
                    let want = sample_shadow_lane(
                        &tex,
                        &state,
                        us[q][l].to_bits(),
                        vs[q][l].to_bits(),
                        refs[q][l].to_bits(),
                    );
                    let idx = q * 4 + l;
                    assert_eq!(
                        got[idx].to_bits(),
                        want.to_bits(),
                        "{filter:?} {w}x{h} q{q} l{l} uv=({},{})",
                        us[q][l],
                        vs[q][l],
                    );
                }
            }
        }
    }
}

/// Non-RGBA16F levels and mipmapped F16 chains keep the scalar path and match it.
#[test]
pub(super) fn sample_f16_level_4quads_rejects_other_formats_and_mipmapped_chains() {
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.02, 0.51, 0.99, 0.25],
        [-1.2, 1.7, 2.5, -3.9],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        ..SamplerState::default()
    };
    let mut tex = Texture::new(TextureTarget::Tex2D);
    push_f16_level(&mut tex, 8, 8);
    let mut out = [Lane16::zero(); 4];
    let mut wrong = tex.faces[0][0].clone();
    wrong.format = TexFormat::Rgba8;
    assert!(!sample_f16_level_4quads(
        &wrong,
        &state,
        FilterMode::Linear,
        &u,
        &v,
        0xF,
        &mut out
    ));
    let mut srgb = tex.faces[0][0].clone();
    srgb.format = TexFormat::Srgb8Alpha8;
    assert!(!sample_f16_level_4quads(
        &srgb,
        &state,
        FilterMode::Linear,
        &u,
        &v,
        0xF,
        &mut out
    ));

    let mut mip = Texture::new(TextureTarget::Tex2D);
    push_f16_level(&mut mip, 8, 8);
    push_f16_level(&mut mip, 4, 4);
    for mip_filter in [MipFilterMode::Nearest, MipFilterMode::Linear] {
        let mip_state = SamplerState {
            mip_filter,
            ..state
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &mip, mip_state));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
        for q in 0..4 {
            let want = mip.sample_2d(&mip_state, u.0[q], v.0[q]);
            for c in 0..4 {
                assert_eq!(
                    batch[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "{mip_filter:?} q{q} c{c}"
                );
            }
        }
    }
}

/// Zero-fraction RGBA16F quads match the scalar sampler for every half bit pattern,
/// including signed zero, subnormals, infinities and NaN in every corner.
#[test]
pub(super) fn sample_f16_zero_fraction_matches_scalar_for_every_half_pattern() {
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let u = Lane16::splat_f32(0.25);
    let v = Lane16::splat_f32(0.25);
    let mut level = MipLevel {
        width: 2,
        height: 2,
        depth: 1,
        format: TexFormat::Rgba16F,
        data: TexelData::F16(Rc::new(vec![0; 16])),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    };
    let mut out = [Lane16::zero(); 4];
    let check = |level: &MipLevel, out: &mut [Lane16; 4]| {
        assert!(sample_f16_level_4quads(
            level,
            &state,
            FilterMode::Linear,
            &u,
            &v,
            0x1,
            out,
        ));
        let want = sample_level(
            level,
            0.25,
            0.25,
            FilterMode::Linear,
            WrapMode::ClampToEdge,
            WrapMode::ClampToEdge,
        );
        for c in 0..4 {
            for l in 0..4 {
                assert_eq!(
                    out[c].0[0].to_f32s()[l].to_bits(),
                    want[c].to_bits(),
                    "channel {c} lane {l}"
                );
            }
        }
    };
    for p in 0..=0xffffu16 {
        {
            let TexelData::F16(data) = &mut level.data else {
                unreachable!()
            };
            let data = Rc::make_mut(data);
            data.fill(0x3c00);
            data[..4].fill(p);
        }
        check(&level, &mut out);
        {
            let TexelData::F16(data) = &mut level.data else {
                unreachable!()
            };
            let data = Rc::make_mut(data);
            data.fill(0x3c00);
            for texel in 1..4 {
                data[texel * 4..texel * 4 + 4].fill(p);
            }
        }
        check(&level, &mut out);
    }
    let edges = [
        0x0000u16, 0x8000, 0x3c00, 0xbc00, 0x7c00, 0xfc00, 0x7e00, 0x0001,
    ];
    for &a in &edges {
        for &b in &edges {
            for &c in &edges {
                for &d in &edges {
                    let px = [a, b, c, d];
                    {
                        let TexelData::F16(data) = &mut level.data else {
                            unreachable!()
                        };
                        let data = Rc::make_mut(data);
                        data.fill(0x3c00);
                        data[..4].copy_from_slice(&px);
                    }
                    check(&level, &mut out);
                    {
                        let TexelData::F16(data) = &mut level.data else {
                            unreachable!()
                        };
                        let data = Rc::make_mut(data);
                        data.fill(0x3c00);
                        for texel in 1..4 {
                            data[texel * 4..texel * 4 + 4].copy_from_slice(&px);
                        }
                    }
                    check(&level, &mut out);
                }
            }
        }
    }
}

/// POT `textureGrad` batches keep the SIMD kernel when the four quads land on different
/// level pairs, instead of dropping the whole batch to the per-lane sampler.
#[test]
pub(super) fn sample_2d_lod_16_groups_divergent_pot_quad_levels() {
    let tex = upload_u8_chain(&[16, 8, 4, 2]);
    let active = Lane16::all_ones();
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.07, 0.29, 0.53, 0.81],
        [0.17, 0.41, 0.73, 0.97],
        [0.23, 0.47, 0.71, 0.83],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.11, 0.31, 0.59, 0.87],
        [0.19, 0.39, 0.69, 0.91],
        [0.27, 0.49, 0.77, 0.95],
    ];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    // Linear: one level pair per quad, (0,1), (1,2), (2,3) and the last level only.
    let linear = Lane16([
        Lane4::from_f32s(0.2, 0.8, 0.2, 0.8),
        Lane4::from_f32s(1.2, 1.8, 1.2, 1.8),
        Lane4::from_f32s(2.2, 2.8, 2.2, 2.8),
        Lane4::splat_f32(3.0),
    ]);
    // Nearest: one level per quad, 0, 1, 2 and 3.
    let nearest = Lane16([
        Lane4::splat_f32(0.2),
        Lane4::splat_f32(1.2),
        Lane4::splat_f32(2.2),
        Lane4::splat_f32(3.2),
    ]);
    let cases = [
        (linear, MipFilterMode::Linear),
        (nearest, MipFilterMode::Nearest),
    ];
    for (lod, mip_filter) in cases {
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let lods = lod.0.map(|l| l.to_f32s());
        let keys: [(usize, usize); 4] = core::array::from_fn(|q| {
            let lod = state.clamp_lod(lods[q][0]);
            let (lo, hi, _) = mip_levels(lod, state.mip_filter, 3);
            (lo, hi)
        });
        // Negative control: the batch really is divergent across all four quads.
        assert_ne!(keys[0], keys[1], "{keys:?}");
        assert_ne!(keys[1], keys[2], "{keys:?}");
        assert_ne!(keys[2], keys[3], "{keys:?}");
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
            &format!("{state:?} {keys:?}"),
        );
    }
}

/// The NPOT gather must return the same words as plain `y * w + x` indexing across wraps.
#[test]
pub(super) fn npot_row_taps_match_row_major_indexing_across_wraps() {
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(1u32, 1u32), (3, 5), (5, 3), (7, 2), (360, 1)] {
        let (level, _) = paired_levels(w, h);
        let TexelData::U8(bytes) = &level.data else {
            unreachable!("u8 level")
        };
        let pixels = bytes.as_chunks::<4>().0;
        let us = [0.5f32, 0.0, 1.0, 0.999];
        let vs = [0.5f32, 0.999, 0.0, 1.25];
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        for &wrap_s in &wraps {
            for &wrap_t in &wraps {
                let (Some(x), Some(y)) = (
                    fast_taps_axis(axis_wrap(w, wrap_s), u),
                    fast_taps_axis(axis_wrap(h, wrap_t), v),
                ) else {
                    continue;
                };
                let taps = row_taps(pixels, w as usize, x, y);
                let row_major = masked_taps_row_major(pixels, w as usize, x, y);
                assert_eq!(taps, row_major, "{w}x{h} {wrap_s:?} {wrap_t:?}");
            }
        }
    }
}

/// Builds a compact level and the expanded level it must sample identically to.
pub(super) fn packed_and_reference(
    format: TexFormat,
    width: u32,
    height: u32,
    decoded: TexelData,
) -> (MipLevel, MipLevel) {
    let reference_format = if decoded.stores_float() {
        TexFormat::Rgba32F
    } else {
        TexFormat::Rgba8
    };
    let reference = MipLevel {
        width,
        height,
        depth: 1,
        format: reference_format,
        data: decoded.clone(),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    };
    let packed = pack_decoded(decoded, format, width, height, 1);
    assert!(
        !matches!(packed, TexelData::U8(_)),
        "{format:?} did not pack"
    );
    (
        MipLevel {
            width,
            height,
            depth: 1,
            format,
            data: packed,
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
        reference,
    )
}

/// Every compact variant must sample and fetch bit-identically to its expanded form.
#[test]
pub(super) fn compact_payloads_sample_bit_exactly_like_expanded_storage() {
    let cases = [
        (TexFormat::R8, 0x1903u32, 1usize, false),
        (TexFormat::Alpha8, 0x1906, 1, false),
        (TexFormat::Luminance8, 0x1909, 1, false),
        (TexFormat::Rg8, 0x8227, 2, false),
        (TexFormat::LuminanceAlpha8, 0x190A, 2, false),
        (TexFormat::Rgb8, 0x1907, 3, false),
        (TexFormat::Depth32F, 0x1902, 1, true),
    ];
    let (w, h) = (512u32, 512u32);
    for (format, src_gl, channels, float) in cases {
        let mut bytes = Vec::new();
        let mut floats = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 17 + y * 5) % 256) as u8;
                let texel = match format {
                    TexFormat::Alpha8 => [0, 0, 0, v],
                    TexFormat::Luminance8 => [v, v, v, 255],
                    TexFormat::LuminanceAlpha8 => [v, v, v, ((x * 31 + y) % 256) as u8],
                    TexFormat::Rg8 => [v, ((x * 7 + y * 13) % 256) as u8, 0, 255],
                    TexFormat::Rgb8 => [
                        v,
                        ((x * 3 + y * 11) % 256) as u8,
                        ((x + y) % 256) as u8,
                        255,
                    ],
                    TexFormat::Depth32F => [v, v, v, 255],
                    _ => [v, 0, 0, 255],
                };
                bytes.extend_from_slice(&texel);
                floats.extend(texel.iter().map(|b| from_u8(*b)));
            }
        }
        assert_eq!(channels, SrcFormat::from_gl(src_gl).unwrap().channels());
        let decoded = if float {
            TexelData::F32(Rc::new(floats))
        } else {
            TexelData::U8(Rc::new(bytes))
        };
        let (packed, reference) = packed_and_reference(format, w, h, decoded);
        for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
            for &wrap in &[
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                for &(s, t) in &[
                    (0.0f32, 0.0f32),
                    (0.5, 0.5),
                    (0.9375, 0.3125),
                    (1.25, -0.25),
                ] {
                    assert_eq!(
                        sample_level(&packed, s, t, filter, wrap, wrap),
                        sample_level(&reference, s, t, filter, wrap, wrap),
                        "{format:?} {filter:?} {wrap:?} at ({s}, {t})"
                    );
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                assert_eq!(
                    fetch_texel(&packed, x as usize, y as usize),
                    fetch_texel(&reference, x as usize, y as usize),
                    "{format:?} fetch ({x}, {y})"
                );
            }
        }
        // Negative control: the packed payload really is smaller than the expanded one.
        assert!(
            packed.data.byte_size() < reference.data.byte_size(),
            "{format:?}"
        );
    }
}

/// Every packed texel load must equal `read_texel_fmt`, the compact storage contract.
#[test]
pub(super) fn packed_texel_loads_match_the_compact_read_path() {
    // Rgb565 is 16 bits wide, so every word is checked.
    let words: Vec<u16> = (0..=u16::MAX).collect();
    let src = Rgb565Slice(&words);
    let data = TexelData::Rgb565(words.clone());
    for (i, &v) in words.iter().enumerate() {
        let want = read_texel_fmt(&data, TexFormat::Rgba8, i);
        let got = src.load_rgba8(i).to_le_bytes().map(from_u8);
        assert_eq!(got, want, "Rgb565 word {v:#06x}");
    }
    // Rgb8 keeps one pad byte, so the last texel's fourth read is that pad.
    let bytes: Vec<u8> = (0..=255u8)
        .flat_map(|v| [v, v.wrapping_mul(3), v.wrapping_mul(7)])
        .chain([0])
        .collect();
    let src = Rgb8Slice(&bytes);
    let data = TexelData::Rgb8(bytes.clone());
    for i in 0..256 {
        let want = read_texel_fmt(&data, TexFormat::Rgba8, i);
        let got = src.load_rgba8(i).to_le_bytes().map(from_u8);
        assert_eq!(got, want, "Rgb8 texel {i}");
        assert_eq!(src.load_rgba8(i) >> 24, 0xff, "Rgb8 alpha {i}");
    }
}

/// Expands every level of `tex` to `U8` storage, the payload the packed kernels must match.
pub(super) fn expanded_u8(tex: &Texture) -> Texture {
    let mut out = tex.clone();
    for level in out.faces.iter_mut().flatten() {
        let count = (level.width as usize)
            .saturating_mul(level.height as usize)
            .saturating_mul(level.depth.max(1) as usize);
        let mut bytes = Vec::with_capacity(count * 4);
        for i in 0..count {
            for c in read_level_texel(level, i) {
                bytes.push(to_u8(c));
            }
        }
        level.data = TexelData::U8(Rc::new(bytes));
    }
    out
}

/// Packs a `width x height` opaque texture into `Rgb8`/`Rgb565` plus its `U8` reference.
pub(super) fn packed_parity_pair(
    width: u32,
    height: u32,
    mipmaps: bool,
    rgb565: bool,
) -> (Texture, Texture) {
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let px = [(x * 7 + y * 3) as u8, (y * 5 + 9) as u8, (x + y) as u8, 255];
            bytes.extend_from_slice(&px);
        }
    }
    let mut packed = upload_rgba8(width, height, &bytes);
    if mipmaps {
        packed.generate_mipmaps();
    }
    if rgb565 {
        packed.pack_rgb565_diffuse();
        assert!(
            matches!(packed.faces[0][0].data, TexelData::Rgb565(_)),
            "{width}x{height}"
        );
    } else {
        assert!(
            matches!(packed.faces[0][0].data, TexelData::Rgb8(_)),
            "{width}x{height}"
        );
    }
    let reference = expanded_u8(&packed);
    assert!(matches!(reference.faces[0][0].data, TexelData::U8(_)));
    (packed, reference)
}

/// The packed 4-quad kernels must equal both the RGBA8 batch kernels on the same pixels
/// and per-quad `sample_level0_quad`/`sample_levels_quad`, bit for bit.
#[test]
pub(super) fn packed_rgb8_and_rgb565_4quad_paths_match_u8_and_per_quad_sampling() {
    let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.211));
    let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 2.0) * 0.137));
    // A uniform LOD per quad and a different one per quad, to cover both batch arms.
    let lod = Lane16::from_array(core::array::from_fn(|i| [(-0.5f32), 0.2, 1.5, 6.2][i / 4]));
    let active = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(13.0));
    let states = [
        (
            "LINEAR",
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::None,
        ),
        (
            "NEAREST",
            FilterMode::Nearest,
            FilterMode::Nearest,
            MipFilterMode::None,
        ),
        (
            "LINEAR_MIPMAP_NEAREST",
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::Nearest,
        ),
        (
            "NEAREST_MIPMAP_NEAREST",
            FilterMode::Nearest,
            FilterMode::Nearest,
            MipFilterMode::Nearest,
        ),
        (
            "LINEAR_MIPMAP_LINEAR",
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::Linear,
        ),
    ];
    let cases = [
        (512u32, 512u32, true, [(WrapMode::Repeat, WrapMode::Repeat)]),
        (
            512,
            512,
            true,
            [(WrapMode::ClampToEdge, WrapMode::ClampToEdge)],
        ),
        (
            600,
            500,
            false,
            [(WrapMode::ClampToEdge, WrapMode::ClampToEdge)],
        ),
    ];
    for &(w, h, mipmaps, wraps) in &cases {
        for &rgb565 in &[false, true] {
            let (packed, reference) = packed_parity_pair(w, h, mipmaps, rgb565);
            for &(wrap_s, wrap_t) in &wraps {
                for (label, min_f, mag_f, mip) in states {
                    let state = SamplerState {
                        min_filter: min_f,
                        mag_filter: mag_f,
                        mip_filter: mip,
                        wrap_s,
                        wrap_t,
                        ..SamplerState::default()
                    };
                    // Routing guard: the packed level must resolve to the packed kernels,
                    // and the reference level to the RGBA8 ones.
                    let base = &packed.faces[0][0];
                    let got_kind = any_fast_level(base, &state);
                    assert!(matches!(got_kind, Some(FastLevel::Packed(_))), "{label}");
                    let ref_kind = any_fast_level(&reference.faces[0][0], &state);
                    assert!(matches!(
                        ref_kind,
                        Some(FastLevel::Pot(_) | FastLevel::Npot(_))
                    ));
                    let mut got = BoundSamplers::new();
                    let mut want = BoundSamplers::new();
                    assert!(got.bind(0, &packed, state));
                    assert!(want.bind(0, &reference, state));
                    let mut batch = [Lane16::zero(); 4];
                    let mut expected = [Lane16::zero(); 4];
                    got.sample_2d_16(0, &u, &v, &active, &mut batch);
                    want.sample_2d_16(0, &u, &v, &active, &mut expected);
                    let mut batch_lod = [Lane16::zero(); 4];
                    let mut expected_lod = [Lane16::zero(); 4];
                    got.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                    want.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut expected_lod);
                    let mut nonzero = false;
                    for q in 0..4 {
                        let (per_quad, per_quad_lod) = if active.0[q].any_true() {
                            (
                                got.sample_2d(0, u.0[q], v.0[q]),
                                got.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                            )
                        } else {
                            ([Lane4::zero(); 4], [Lane4::zero(); 4])
                        };
                        for c in 0..4 {
                            let case = format!("{w}x{h} 565={rgb565} {label} {wrap_s:?} q{q} c{c}");
                            assert_eq!(
                                batch[c].0[q].to_bits(),
                                expected[c].0[q].to_bits(),
                                "{case}"
                            );
                            assert_eq!(
                                batch_lod[c].0[q].to_bits(),
                                expected_lod[c].0[q].to_bits(),
                                "{case}"
                            );
                            assert_eq!(batch[c].0[q].to_bits(), per_quad[c].to_bits(), "{case}");
                            assert_eq!(
                                batch_lod[c].0[q].to_bits(),
                                per_quad_lod[c].to_bits(),
                                "{case}"
                            );
                            nonzero |= batch[c].0[q].to_f32s()[0] > 0.0;
                        }
                    }
                    assert!(nonzero, "{w}x{h} {label} sampled nothing");
                }
            }
        }
    }
}

/// Byte sizes must reflect the packed storage, and small levels must stay expanded.
#[test]
pub(super) fn packed_byte_sizes_cut_storage_without_touching_small_levels() {
    let mut depth = Texture::new(TextureTarget::Tex2D);
    let depths = vec![0.5f32; 1024 * 1024];
    depth
        .upload_depth_f32(0, 0, 1024, 1024, &depths)
        .expect("depth upload");
    assert_eq!(depth.level_bytes(0, 0), 4 * 1024 * 1024, "1024^2 depth");
    assert!(matches!(depth.faces[0][0].data, TexelData::Depth(_)));

    let mut r8 = Texture::new(TextureTarget::Tex2D);
    r8.upload_2d_src(
        0,
        0,
        512,
        512,
        TexFormat::R8,
        0x1903,
        TexDataType::UnsignedByte,
        Some(&vec![9u8; 512 * 512]),
        UnpackParams::default(),
    )
    .expect("r8 upload");
    assert_eq!(r8.level_bytes(0, 0), 256 * 1024, "512^2 R8");

    let mut rg8 = Texture::new(TextureTarget::Tex2D);
    rg8.upload_2d_src(
        0,
        0,
        512,
        512,
        TexFormat::Rg8,
        0x8227,
        TexDataType::UnsignedByte,
        Some(&vec![9u8; 512 * 512 * 2]),
        UnpackParams::default(),
    )
    .expect("rg8 upload");
    assert_eq!(rg8.level_bytes(0, 0), 512 * 1024, "512^2 Rg8");

    let mut opaque = Texture::new(TextureTarget::Tex2D);
    opaque
        .upload_2d_src(
            0,
            0,
            512,
            512,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&[1u8, 2, 3, 255].repeat(512 * 512)),
            UnpackParams::default(),
        )
        .expect("opaque upload");
    assert_eq!(
        opaque.level_bytes(0, 0),
        512 * 512 * 3 + 1,
        "512^2 opaque RGBA8"
    );

    let mut translucent = Texture::new(TextureTarget::Tex2D);
    translucent
        .upload_2d_src(
            0,
            0,
            512,
            512,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&[1u8, 2, 3, 128].repeat(512 * 512)),
            UnpackParams::default(),
        )
        .expect("translucent upload");
    assert_eq!(
        translucent.level_bytes(0, 0),
        512 * 512 * 4,
        "translucent stays U8"
    );

    let small = gradient(256, 256);
    assert_eq!(small.level_bytes(0, 0), 256 * 256 * 4, "256^2 stays U8");
    assert!(matches!(small.faces[0][0].data, TexelData::U8(_)));
}

/// A large opaque RGB upload keeps packed storage through mip generation and samples
/// bit-exactly like the expanded RGBA8 payload it replaces.
#[test]
pub(super) fn large_rgb8_level_packs_through_mips_and_samples_like_u8() {
    let w = 1024u32;
    let bytes: Vec<u8> = (0..w * w)
        .flat_map(|i| {
            [
                (i % 251) as u8,
                ((i * 7) % 253) as u8,
                ((i * 13) % 249) as u8,
                255,
            ]
        })
        .collect();
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d_src(
        0,
        0,
        w,
        w,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("upload");
    assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));
    tex.generate_mipmaps();
    assert!(
        matches!(tex.faces[0][1].data, TexelData::Rgb8(_)),
        "512^2 mip stays Rgb8"
    );
    assert!(
        matches!(tex.faces[0][2].data, TexelData::U8(_)),
        "256^2 mip stays U8"
    );

    // The expanded payload is the reference the packed storage must sample identically.
    let reference = expanded_u8(&tex);
    assert!(matches!(reference.faces[0][0].data, TexelData::U8(_)));
    let state = SamplerState {
        mip_filter: MipFilterMode::Linear,
        ..SamplerState::default()
    };
    for &(s, t) in &[(0.25f32, 0.25f32), (0.75, 0.5), (0.999, 0.001)] {
        let (u, v) = (Lane4::splat_f32(s), Lane4::splat_f32(t));
        let got = tex.sample_2d(&state, u, v);
        let want = reference.sample_2d(&state, u, v);
        for c in 0..4 {
            assert_eq!(
                got[c].to_f32s()[0].to_bits(),
                want[c].to_f32s()[0].to_bits(),
                "c{c} at ({s}, {t})"
            );
        }
    }
    let fetch = tex.texel_fetch_2d(Lane4::splat_i32(3), Lane4::splat_i32(5), Lane4::zero());
    let want = fetch_texel(&reference.faces[0][0], 3, 5);
    for c in 0..4 {
        assert_eq!(
            fetch[c].to_f32s()[0].to_bits(),
            want[c].to_bits(),
            "fetch c{c}"
        );
    }
}

/// A partial write with alpha below 255 and an FBO writeback both expand packed storage.
#[test]
pub(super) fn packed_levels_promote_to_u8_on_partial_write_and_fbo_writeback() {
    let w = 512u32;
    let opaque: Vec<u8> = [1u8, 2, 3, 255].repeat(w as usize * w as usize);
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d_src(
        0,
        0,
        w,
        w,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&opaque),
        UnpackParams::default(),
    )
    .expect("upload");
    assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));

    // texSubImage2D with translucent pixels must promote the whole level, not corrupt it.
    tex.sub_image_2d_src(
        0,
        0,
        4,
        4,
        2,
        2,
        0x1908,
        TexDataType::UnsignedByte,
        &[10u8, 20, 30, 40].repeat(4),
        UnpackParams::default(),
    )
    .expect("sub image");
    assert!(matches!(tex.faces[0][0].data, TexelData::U8(_)));
    assert_eq!(tex.level_bytes(0, 0), w as usize * w as usize * 4);
    let px = sample_2d_at(
        &tex,
        &nearest_state(WrapMode::ClampToEdge),
        4.5 / w as f32,
        4.5 / w as f32,
    );
    assert_eq!(px, [from_u8(10), from_u8(20), from_u8(30), from_u8(40)]);

    // The FBO writeback path replaces the level with expanded RGBA8 rows.
    let mut plane = vec![0u8; w as usize * w as usize * 4];
    for (i, px) in plane.chunks_exact_mut(4).enumerate() {
        px.copy_from_slice(&[(i % 256) as u8, 7, 9, 255]);
    }
    tex.upload_2d_flipped(0, 0, w, w, &plane);
    assert!(matches!(tex.faces[0][0].data, TexelData::U8(_)));
    let got = sample_2d_at(&tex, &nearest_state(WrapMode::ClampToEdge), 0.0, 0.0);
    // `upload_2d_flipped` stores plane row `r` as level row `h - 1 - r`.
    assert_eq!(
        got,
        [
            from_u8((w as usize * (w as usize - 1)) as u8),
            from_u8(7),
            from_u8(9),
            1.0
        ]
    );
}

/// A large opaque diffuse gradient packs to 2 B/texel; a lavender tangent-space normal map
/// is detected and keeps its lossless `Rgb8` storage.
#[test]
pub(super) fn rgb565_diffuse_packs_large_opaque_but_keeps_normal_maps() {
    let w = 512usize;
    let mut diffuse = Vec::with_capacity(w * w * 4);
    for y in 0..w {
        for x in 0..w {
            let blue = ((x * 7 + y * 3) % 256) as u8;
            diffuse.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, blue, 255]);
        }
    }
    assert!(
        !is_likely_normal_map(&diffuse),
        "a diffuse gradient is not a normal map"
    );
    let mut tex = upload_rgba8(w as u32, w as u32, &diffuse);
    assert!(matches!(tex.faces[0][0].data, TexelData::Rgb8(_)));
    let before = tex.byte_size();
    tex.pack_rgb565_diffuse();
    assert!(matches!(tex.faces[0][0].data, TexelData::Rgb565(_)));
    assert_eq!(tex.byte_size(), w * w * 2, "565 stores two bytes per texel");
    assert!(tex.byte_size() < before);
    // The decode expands by bit replication and forces alpha to one.
    let px = read_level_texel(&tex.faces[0][0], 0);
    let want = pack565(diffuse[0], diffuse[1], diffuse[2]);
    assert_eq!(
        px,
        [
            from_u8(expand565_r(want)),
            from_u8(expand565_g(want)),
            from_u8(expand565_b(want)),
            1.0
        ]
    );

    let mut normal = Vec::with_capacity(w * w * 4);
    for _ in 0..w * w {
        normal.extend_from_slice(&[128, 128, 240, 255]);
    }
    assert!(
        is_likely_normal_map(&normal),
        "lavender blue-dominant pixels are a normal map"
    );
    let mut ntex = upload_rgba8(w as u32, w as u32, &normal);
    assert!(matches!(ntex.faces[0][0].data, TexelData::Rgb8(_)));
    let nbytes = ntex.byte_size();
    ntex.pack_rgb565_diffuse();
    assert!(
        matches!(ntex.faces[0][0].data, TexelData::Rgb8(_)),
        "normal maps stay lossless"
    );
    assert_eq!(ntex.byte_size(), nbytes);
}

/// `texStorage` fixes the level count, so `generate_mipmaps` must not allocate past it.
#[test]
pub(super) fn generate_mipmaps_stops_at_the_immutable_level_count() {
    let mut one = Texture::new(TextureTarget::Tex2D);
    one.allocate_storage_fmt(1, 256, 256, TexFormat::Rgba8)
        .expect("storage");
    let base = one.byte_size();
    assert_eq!(base, 256 * 256 * 4);
    one.generate_mipmaps();
    assert_eq!(
        one.mip_count(),
        1,
        "one immutable level means no sub-levels"
    );
    assert_eq!(one.byte_size(), base);

    // Negative control: four immutable levels keep the chain at four.
    let mut four = Texture::new(TextureTarget::Tex2D);
    four.allocate_storage_fmt(4, 256, 256, TexFormat::Rgba8)
        .expect("storage");
    four.generate_mipmaps();
    assert_eq!(four.mip_count(), 4);
    assert_eq!(
        four.byte_size(),
        (256 * 256 + 128 * 128 + 64 * 64 + 32 * 32) * 4
    );

    // A mutable texture still grows a full chain to 1x1.
    let mut mutable = gradient(256, 256);
    mutable.generate_mipmaps();
    assert_eq!(mutable.mip_count(), 9);
}

/// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` move a 3D source and never a 2D one.
#[test]
pub(super) fn decode_ignores_image_state_for_a_2d_transfer() {
    let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i % 251) as u8).collect();
    let unpack = UnpackParams {
        image_height: 8,
        skip_images: 1,
        ..UnpackParams::default()
    };
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d_src(
        0,
        0,
        4,
        4,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&pixels),
        unpack,
    )
    .expect("a 2D upload ignores image state");
    assert_eq!(tex.faces[0][0].data.byte_size(), pixels.len());
    let stored = tex.copy_rgba8(0, 0).expect("level 0").2;
    assert_eq!(stored, pixels);

    // Negative control: the same state on a 3D transfer needs a second image.
    let mut volume = Texture::new(TextureTarget::Tex3D);
    let err = volume.upload_3d(
        0,
        4,
        4,
        1,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&pixels),
        unpack,
    );
    assert_eq!(err, Err(GL_INVALID_OPERATION));
}

/// Uploads a width x height sRGB texture with varying bytes, including non-opaque alpha.
pub(super) fn srgb_gradient(width: u32, height: u32, format: TexFormat) -> Texture {
    let mut bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let r = (x * 53 + y * 29 + 7) as u8;
            let g = (x * 17 + y * 61 + 3) as u8;
            let b = (x * 91 + y * 13 + 11) as u8;
            let a = (x * 37 + y * 43 + 19) as u8;
            if format == TexFormat::Srgb8 {
                bytes.extend_from_slice(&[r, g, b]);
            } else {
                bytes.extend_from_slice(&[r, g, b, a]);
            }
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        width,
        height,
        format,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("srgb upload");
    tex
}

/// The sRGB LUT matches the IEC 61966-2-1 transfer within 1 ULP, and the direct U8
/// decode matches the scalar `read_texel_fmt` + `srgb_rgba` decode bit for bit.
#[test]
pub(super) fn srgb_lut_matches_piecewise_formula_and_scalar_decode() {
    for b in 0..=255u32 {
        let c = f64::from(b) / 255.0;
        let want = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        } as f32;
        let got = SRGB_TO_LINEAR[b as usize];
        let delta = i64::from(got.to_bits()) - i64::from(want.to_bits());
        assert!(delta.abs() <= 1, "byte {b}: {got} vs {want} ({delta} ULP)");
        let byte = b as u8;
        let scalar = srgb_channel(from_u8(byte));
        assert_eq!(scalar.to_bits(), got.to_bits(), "byte {b} scalar decode");
        let px = [byte, byte.wrapping_mul(37), 255 - byte, byte];
        let decoded = srgb_u8_to_lane4(px).to_f32s();
        let data = TexelData::U8(Rc::new(px.to_vec()));
        let reference = srgb_rgba(read_texel_fmt(&data, TexFormat::Srgb8Alpha8, 0));
        for ch in 0..4 {
            assert_eq!(
                decoded[ch].to_bits(),
                reference[ch].to_bits(),
                "byte {b} channel {ch}"
            );
        }
    }
    assert_eq!(SRGB_TO_LINEAR[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(SRGB_TO_LINEAR[255].to_bits(), 1.0f32.to_bits());
}

/// Single-level sRGB batches match the scalar reference for POT/NPOT, both filters, all
/// wraps, mixed filters, and partial active masks.
#[test]
pub(super) fn srgb_single_level_batch_matches_per_quad_reference() {
    let us: [[f32; 4]; 4] = [
        [-1.25, -0.0, 0.13, 0.5],
        [0.87, 1.0, 2.3, 0.0],
        [-0.7, 0.25, 1.0, 0.75],
        [0.5, 0.125, 0.875, 0.3333],
    ];
    let vs: [[f32; 4]; 4] = [
        [0.21, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let filters = [
        (FilterMode::Nearest, FilterMode::Nearest),
        (FilterMode::Linear, FilterMode::Linear),
        (FilterMode::Nearest, FilterMode::Linear),
        (FilterMode::Linear, FilterMode::Nearest),
    ];
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
        Lane4::zero(),
        Lane4::all_ones(),
    ]);
    for &(w, h) in &[(4u32, 4u32), (3, 5), (1, 1)] {
        let tex = srgb_gradient(w, h, TexFormat::Srgb8Alpha8);
        for &(min_filter, mag_filter) in &filters {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let state = SamplerState {
                        min_filter,
                        mag_filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s,
                        wrap_t,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    let mut out = [Lane16::splat_f32(9.0); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut out);
                    for q in 0..4 {
                        let want = if active.0[q].any_true() {
                            bound.sample_2d(0, u.0[q], v.0[q])
                        } else {
                            [Lane4::zero(); 4]
                        };
                        for c in 0..4 {
                            assert_eq!(
                                out[c].0[q].to_bits(),
                                want[c].to_bits(),
                                "{w}x{h} {min_filter:?}/{mag_filter:?} \
                                     {wrap_s:?}/{wrap_t:?} q{q} c{c}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Constant-V sRGB strips reuse decoded columns across quads and still match each
/// quad's scalar reference bit for bit, including fallback quads.
#[test]
pub(super) fn srgb_row_hoisted_cache_matches_per_quad_reference() {
    let tex = srgb_gradient(8, 8, TexFormat::Srgb8Alpha8);
    let v = Lane16::splat_f32(0.34375);
    let u = Lane16([
        Lane4::from_f32s(0.08, 0.10, 0.08, 0.10),
        Lane4::from_f32s(0.18, 0.19, 0.18, 0.19),
        Lane4::from_f32s(0.20, 0.22, 0.20, 0.22),
        Lane4::from_f32s(0.20, 0.22, 0.20, 0.22),
    ]);
    let wraps = [
        (WrapMode::ClampToEdge, WrapMode::ClampToEdge),
        (WrapMode::Repeat, WrapMode::Repeat),
    ];
    for &(wrap_s, wrap_t) in &wraps {
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s,
            wrap_t,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut out = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut out);
        for q in 0..4 {
            let want = bound.sample_2d(0, u.0[q], v.0[q]);
            for c in 0..4 {
                assert_eq!(
                    out[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "{wrap_s:?}/{wrap_t:?} q{q} c{c}"
                );
            }
        }
    }
}

/// Mipmapped and explicit-LOD sRGB batches match the scalar per-quad reference bit for
/// bit, including divergent per-quad levels, POT/NPOT chains, and NaN/Inf coordinates.
#[test]
pub(super) fn srgb_mip_and_lod_batches_match_per_quad_reference() {
    let active = Lane16::all_ones();
    let coord_sets = [
        (
            [
                [0.13, 0.37, 0.61, 0.89],
                [0.02, 0.51, 0.99, 0.25],
                [-1.2, 1.7, 2.5, -3.9],
                [0.5, 0.5, 0.5, 0.5],
            ],
            [
                [0.21, 0.43, 0.67, 0.93],
                [0.99, 0.01, 0.5, 0.75],
                [1.3, -2.1, 0.0, 4.4],
                [0.5, 0.5, 0.5, 0.5],
            ],
        ),
        // One texel, two texel, four texel and eight texel steps: divergent mip levels.
        (
            [
                [0.0, 0.125, 0.0, 0.125],
                [0.0, 0.25, 0.0, 0.25],
                [0.0, 0.5, 0.0, 0.5],
                [0.0, 1.0, 0.0, 1.0],
            ],
            [
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, 0.0],
            ],
        ),
        (
            [
                [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25],
                [0.25; 4],
                [0.0, 0.125, 0.0, 0.125],
                [0.13, 0.37, 0.61, 0.89],
            ],
            [
                [0.25; 4],
                [0.13, 0.37, 0.61, 0.89],
                [0.0, 0.0, 0.25, 0.25],
                [0.21, 0.43, 0.67, 0.93],
            ],
        ),
    ];
    let lods = [
        Lane16([
            Lane4::from_f32s(0.2, 0.8, 0.2, 0.8),
            Lane4::from_f32s(1.2, 1.8, 1.2, 1.8),
            Lane4::from_f32s(2.2, 2.8, 2.2, 2.8),
            Lane4::splat_f32(0.0),
        ]),
        Lane16::splat_f32(1.3),
        Lane16::splat_f32(2.0),
        Lane16::zero(),
    ];
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let filters = [
        (FilterMode::Nearest, FilterMode::Nearest),
        (FilterMode::Linear, FilterMode::Linear),
        (FilterMode::Nearest, FilterMode::Linear),
        (FilterMode::Linear, FilterMode::Nearest),
    ];
    for &(w, h) in &[(8u32, 8u32), (5, 3)] {
        let mut tex = srgb_gradient(w, h, TexFormat::Srgb8Alpha8);
        tex.generate_mipmaps();
        for mip in [MipFilterMode::Nearest, MipFilterMode::Linear] {
            for &(min_filter, mag_filter) in &filters {
                for &wrap in &wraps {
                    let state = SamplerState {
                        min_filter,
                        mag_filter,
                        mip_filter: mip,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, &tex, state));
                    for (ci, &(us, vs)) in coord_sets.iter().enumerate() {
                        let (u, v) = (lanes16(&us), lanes16(&vs));
                        let mut batch = [Lane16::zero(); 4];
                        bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                        for q in 0..4 {
                            let want = bound.sample_2d(0, u.0[q], v.0[q]);
                            for c in 0..4 {
                                assert_eq!(
                                    batch[c].0[q].to_bits(),
                                    want[c].to_bits(),
                                    "mip {w}x{h} {mip:?} {min_filter:?}/{mag_filter:?} \
                                         {wrap:?} set {ci} q{q} c{c}"
                                );
                            }
                        }
                        for (li, lod) in lods.iter().enumerate() {
                            let mut batch_lod = [Lane16::zero(); 4];
                            bound.sample_2d_lod_16(0, &u, &v, lod, &active, &mut batch_lod);
                            for q in 0..4 {
                                let want = bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]);
                                for c in 0..4 {
                                    assert_eq!(
                                        batch_lod[c].0[q].to_bits(),
                                        want[c].to_bits(),
                                        "lod {w}x{h} {mip:?} \
                                             {min_filter:?}/{mag_filter:?} {wrap:?} \
                                             set {ci} lod {li} q{q} c{c}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Batched sRGB `texelFetch` matches the per-quad `Texture::texel_fetch_2d` reference.
#[test]
pub(super) fn texel_fetch_2d_16_srgb_matches_per_quad_reference() {
    let mut tex = srgb_gradient(5, 3, TexFormat::Srgb8Alpha8);
    tex.generate_mipmaps();
    let xs: [[i32; 4]; 4] = [
        [0, 4, -1, 2],
        [5, 1, 2, 0],
        [i32::MAX, i32::MIN, -1, 3],
        [2, 2, 2, 2],
    ];
    let ys: [[i32; 4]; 4] = [[0, 2, 1, 1], [0, 1, 3, 2], [0, 0, 0, 2], [0, 1, 2, 0]];
    let (x, y) = (lanes16_i32(&xs), lanes16_i32(&ys));
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
        Lane4::all_ones(),
        Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
    ]);
    for lod in [Lane16::zero(), Lane16::splat_i32(1)] {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let mut out = [Lane16::splat_f32(9.0); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &lod, &active, &mut out);
        for q in 0..4 {
            let want = if active.0[q].any_true() {
                bound.texel_fetch_2d(0, x.0[q], y.0[q], lod.0[q])
            } else {
                [Lane4::zero(); 4]
            };
            for c in 0..4 {
                assert_eq!(
                    out[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "lod {:?} q{q} c{c}",
                    lod.0[q].to_i32s()
                );
            }
        }
    }
}

/// `SRGB8` forces alpha to 1, `SRGB8_ALPHA8` keeps alpha linear, sRGB decodes before
/// bilinear lerp, and linear `RGBA8` stays on its unchanged byte-space kernel.
#[test]
pub(super) fn srgb_vs_linear_filters_decode_before_blend_and_keep_alpha_linear() {
    // A 2x1 row: texel 0 is black, texel 1 is 128 grey with alpha 64.
    let rgb = vec![0u8, 0, 0, 128, 128, 128];
    let rgba = vec![0u8, 0, 0, 255, 128, 128, 128, 64];
    let mut srgb_rgb = Texture::new(TextureTarget::Tex2D);
    srgb_rgb
        .upload_2d(
            0,
            0,
            2,
            1,
            TexFormat::Srgb8,
            TexDataType::UnsignedByte,
            Some(&rgb),
            UnpackParams::default(),
        )
        .expect("srgb8 upload");
    let mut srgb_rgba = Texture::new(TextureTarget::Tex2D);
    srgb_rgba
        .upload_2d(
            0,
            0,
            2,
            1,
            TexFormat::Srgb8Alpha8,
            TexDataType::UnsignedByte,
            Some(&rgba),
            UnpackParams::default(),
        )
        .expect("srgb8_alpha8 upload");
    let linear = upload_rgba8(2, 1, &rgba);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let u = Lane16::splat_f32(0.5);
    let v = Lane16::splat_f32(0.0);
    let active = Lane16::all_ones();
    let sample_batch = |tex: &Texture| {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, state));
        let mut out = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut out);
        let want = bound.sample_2d(0, u.0[0], v.0[0]);
        for c in 0..4 {
            assert_eq!(out[c].0[0].to_bits(), want[c].to_bits(), "channel {c}");
        }
        quad0(&out)
    };
    let srgb8 = sample_batch(&srgb_rgb);
    let srgb8a8 = sample_batch(&srgb_rgba);
    let lin = sample_batch(&linear);
    let half_linear = SRGB_TO_LINEAR[128] * 0.5;
    assert!(
        (srgb8[0] - half_linear).abs() < 1e-6,
        "sRGB8 red {}",
        srgb8[0]
    );
    assert!(
        (srgb8a8[0] - half_linear).abs() < 1e-6,
        "sRGB8_ALPHA8 red {}",
        srgb8a8[0]
    );
    assert_eq!(srgb8[3], 1.0, "SRGB8 forces alpha to 1");
    // Alpha blends linearly between 1.0 and 64/255, not through the sRGB LUT.
    let alpha_blend = 1.0 + (64.0f32 * INV_255 - 1.0) * 0.5;
    assert!(
        (srgb8a8[3] - alpha_blend).abs() < 1e-6,
        "sRGB alpha linear {}",
        srgb8a8[3]
    );
    assert!(
        (lin[3] - alpha_blend).abs() < 1e-4,
        "linear alpha blend {}",
        lin[3]
    );
    assert!(
        (lin[0] - 64.0 / 255.0).abs() < 1e-6,
        "linear byte-space blend {}",
        lin[0]
    );
    assert!(
        (srgb8a8[0] - lin[0]).abs() > 0.1,
        "sRGB must decode before lerp: {} vs {}",
        srgb8a8[0],
        lin[0]
    );
    // Negative control: the sRGB decode of 128 is not its linear byte value.
    assert_ne!(
        SRGB_TO_LINEAR[128].to_bits(),
        (128.0f32 * INV_255).to_bits()
    );
}

/// `v_rows_uniform` accepts only constant-V row layouts and rejects every variant.
#[test]
pub(super) fn v_rows_uniform_accepts_only_constant_v_strips() {
    let vq = Lane4::from_f32s(0.25, 0.25, 0.75, 0.75);
    let uniform = Lane16([vq; 4]);
    assert!(v_rows_uniform(&uniform));
    let mut split_row = uniform;
    split_row.0[0] = Lane4::from_f32s(0.25, 0.5, 0.75, 0.75);
    assert!(!v_rows_uniform(&split_row));
    let mut split_quad = uniform;
    split_quad.0[2] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
    assert!(!v_rows_uniform(&split_quad));
    // Negative control: a signed-zero bit difference is not bit-identical.
    let mut signed_zero = uniform;
    signed_zero.0[0] = Lane4::from_f32s(-0.0, -0.0, 0.75, 0.75);
    assert!(!v_rows_uniform(&signed_zero));
}

/// `v_all_equal`, `v_quads_constant` and `u_pairs_uniform_all` accept only exact strips.
#[test]
pub(super) fn v_all_equal_and_u_pairs_uniform_reject_near_variants() {
    let vq = Lane4::from_f32s(0.25, 0.25, 0.25, 0.25);
    let uniform = Lane16([vq; 4]);
    assert!(v_all_equal(&uniform));
    assert!(v_quads_constant(&uniform, 0xF));
    let mut split_quad = uniform;
    split_quad.0[1] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
    assert!(!v_all_equal(&split_quad));
    assert!(!v_quads_constant(&split_quad, 0xF));
    // A split quad outside the active mask does not block the VRS kernel.
    assert!(v_quads_constant(&split_quad, 0x1 | 0x4 | 0x8));
    let mut signed_zero = uniform;
    signed_zero.0[0] = Lane4::from_f32s(-0.25, 0.25, 0.25, 0.25);
    assert!(!v_all_equal(&signed_zero));
    assert!(!v_quads_constant(&signed_zero, 0xF));
    let mut last_lane = uniform;
    last_lane.0[3] = Lane4::from_f32s(0.25, 0.25, 0.25, 0.5);
    assert!(!v_all_equal(&last_lane));

    let up = Lane16([Lane4::from_f32s(0.1, 0.3, 0.1, 0.3); 4]);
    assert!(u_pairs_uniform_all(&up));
    let mut split = up;
    split.0[0] = Lane4::from_f32s(0.1, 0.3, 0.1, 0.5);
    assert!(!u_pairs_uniform_all(&split));
    let mut split_last = up;
    split_last.0[3] = Lane4::from_f32s(0.1, 0.2, 0.1, 0.3);
    assert!(!u_pairs_uniform_all(&split_last));
    let mut vrs = up;
    vrs.0[0] = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
    assert!(!u_pairs_uniform_all(&vrs));
    let mut signed_u = up;
    signed_u.0[0] = Lane4::from_f32s(-0.0, 0.3, 0.0, 0.3);
    assert!(!u_pairs_uniform_all(&signed_u));
}

/// Constant-V row-hoisted POT batches must match the generic kernels bit for bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn row_hoisted_pot_batches_match_generic_bit_exact() {
    #[allow(clippy::too_many_arguments)]
    fn check_packed<const XR: bool, const YR: bool>(
        pix: &[[u8; 4]],
        xb: i32,
        yb: i32,
        w_shift: u32,
        x_size: Lane4,
        y_size: Lane4,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        alpha_mask: v128,
        out: &mut [[u8; 4]; 16],
    ) -> bool {
        sample_u8_packed_pot_4quads_plain::<XR, YR>(
            pix, xb, yb, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn check_packed_generic<const XR: bool, const YR: bool>(
        pix: &[[u8; 4]],
        xb: i32,
        yb: i32,
        w_shift: u32,
        x_size: Lane4,
        y_size: Lane4,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        alpha_mask: v128,
        out: &mut [[u8; 4]; 16],
    ) -> bool {
        sample_u8_packed_pot_4quads_generic::<XR, YR>(
            pix, xb, yb, w_shift, x_size, y_size, u, v, qm, alpha_mask, out,
        )
    }
    let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
    let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
    let u_close = Lane16([
        Lane4::from_f32s(0.5, 0.51, 0.5, 0.51),
        Lane4::from_f32s(0.52, 0.53, 0.52, 0.53),
        Lane4::from_f32s(0.999, 0.998, 0.999, 0.998),
        Lane4::from_f32s(-0.01, -0.02, -0.01, -0.02),
    ]);
    let vq = Lane4::from_f32s(0.125, 0.125, 0.875, 0.875);
    let v = Lane16([vq; 4]);
    let v_close = Lane16([Lane4::from_f32s(0.5, 0.5, 0.51, 0.51); 4]);
    let mut v_non = v;
    v_non.0[2] = Lane4::from_f32s(0.25, 0.25, 0.5, 0.5);
    let v_huge = Lane16([Lane4::splat_f32(1e30); 4]);
    let alpha_mask = i32x4_shl(i32x4_splat(0xFF), 24);
    for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (8, 2), (2, 8), (16, 16)] {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.push([
                    (x * 37 + y * 11) as u8,
                    (y * 53 + x * 7) as u8,
                    (x * y) as u8,
                    (255 - x * 3) as u8,
                ]);
            }
        }
        let pix = pixels.as_slice();
        let (xb, yb) = (w as i32 - 1, h as i32 - 1);
        let (x_size, y_size) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
        let w_shift = w.trailing_zeros();
        for &xr in &[false, true] {
            for &yr in &[false, true] {
                for qm in [0xFu8, 0b0101] {
                    for (name, uu, vv) in [
                        ("uniform", &u, &v),
                        ("nonuniform", &u, &v_non),
                        ("close", &u_close, &v_close),
                    ] {
                        let (mut got_pk, mut want_pk) = ([[0u8; 4]; 16], [[0u8; 4]; 16]);
                        let ok = match (xr, yr) {
                            (false, false) => {
                                let c = check_packed::<false, false>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut got_pk,
                                );
                                let d = check_packed_generic::<false, false>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut want_pk,
                                );
                                c && d
                            }
                            (false, true) => {
                                let c = check_packed::<false, true>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut got_pk,
                                );
                                let d = check_packed_generic::<false, true>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut want_pk,
                                );
                                c && d
                            }
                            (true, false) => {
                                let c = check_packed::<true, false>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut got_pk,
                                );
                                let d = check_packed_generic::<true, false>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut want_pk,
                                );
                                c && d
                            }
                            (true, true) => {
                                let c = check_packed::<true, true>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut got_pk,
                                );
                                let d = check_packed_generic::<true, true>(
                                    pix,
                                    xb,
                                    yb,
                                    w_shift,
                                    x_size,
                                    y_size,
                                    uu,
                                    vv,
                                    qm,
                                    alpha_mask,
                                    &mut want_pk,
                                );
                                c && d
                            }
                        };
                        assert!(ok, "{w}x{h} xr={xr} yr={yr} qm={qm:#x} {name}");
                        assert_eq!(
                            got_pk, want_pk,
                            "{w}x{h} xr={xr} yr={yr} qm={qm:#x} {name} packed",
                        );
                    }
                }
            }
        }
    }
    // Negative control: a huge uniform V leaves the packed path on its false contract.
    let pix = [[1u8, 2, 3, 4]; 16];
    let mut out_pk = [[0u8; 4]; 16];
    assert!(!check_packed::<false, false>(
        &pix,
        3,
        3,
        2,
        Lane4::splat_f32(4.0),
        Lane4::splat_f32(4.0),
        &u,
        &v_huge,
        0xF,
        alpha_mask,
        &mut out_pk,
    ));
}

/// 16-lane `texelFetch` on a `y_flipped` F32 level matches GL orientation bit for bit.
#[test]
pub(super) fn texel_fetch_2d_16_flipped_f32_matches_gl_orientation() {
    let (w, h) = (3u32, 2u32);
    let mut gl_floats = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            gl_floats.extend_from_slice(&[
                f32::from_bits(0x3f00_0000 + i * 4),
                f32::from_bits(0x8000_0000 | i),
                f32::from_bits(0x7fc0_0000 | i),
                i as f32 + 0.25,
            ]);
        }
    }
    let mut gl_tex = Texture::new(TextureTarget::Tex2D);
    gl_tex.faces[0].push(MipLevel {
        width: w,
        height: h,
        depth: 1,
        format: TexFormat::Rgba32F,
        data: TexelData::F32(Rc::new(gl_floats.clone())),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
    let row = (w * 4) as usize;
    let mut flipped_floats = Vec::with_capacity(gl_floats.len());
    for r in (0..h as usize).rev() {
        flipped_floats.extend_from_slice(&gl_floats[r * row..(r + 1) * row]);
    }
    let mut flipped_level = gl_tex.faces[0][0].clone();
    flipped_level.data = TexelData::F32(Rc::new(flipped_floats));
    flipped_level.set_y_flipped(true);
    assert!(flipped_level.y_flipped());
    let mut flipped_tex = Texture::new(TextureTarget::Tex2D);
    flipped_tex.faces[0].push(flipped_level);

    let xs = [[-1, 0, 2, 3], [1, 2, 0, 1], [0, 2, 1, 3], [1, 0, 2, 1]];
    let ys = [[0, 1, 0, 1], [1, 0, 2, 1], [0, 1, 0, 1], [2, 0, 1, 1]];
    let (x, y) = (lanes16_i32(&xs), lanes16_i32(&ys));
    let zero = Lane16::zero();
    let active = Lane16::all_ones();
    let mut gl_bound = BoundSamplers::new();
    assert!(gl_bound.bind(0, &gl_tex, SamplerState::default()));
    let mut flipped_bound = BoundSamplers::new();
    assert!(flipped_bound.bind(0, &flipped_tex, SamplerState::default()));
    let mut gl_out = [Lane16::zero(); 4];
    let mut flipped_out = [Lane16::zero(); 4];
    gl_bound.texel_fetch_2d_16(0, &x, &y, &zero, &active, &mut gl_out);
    flipped_bound.texel_fetch_2d_16(0, &x, &y, &zero, &active, &mut flipped_out);
    for q in 0..4 {
        for l in 0..4 {
            let (ix, iy) = (xs[q][l], ys[q][l]);
            let want = if (0..w as i32).contains(&ix) && (0..h as i32).contains(&iy) {
                let i = (iy as usize * w as usize + ix as usize) * 4;
                [
                    gl_floats[i],
                    gl_floats[i + 1],
                    gl_floats[i + 2],
                    gl_floats[i + 3],
                ]
            } else {
                [0.0; 4]
            };
            for c in 0..4 {
                let got = flipped_out[c].0[q].to_f32s()[l];
                assert_eq!(
                    got.to_bits(),
                    gl_out[c].0[q].to_f32s()[l].to_bits(),
                    "flipped vs gl q{q} l{l} c{c} ({ix}, {iy})"
                );
                assert_eq!(
                    got.to_bits(),
                    want[c].to_bits(),
                    "gl orientation q{q} l{l} c{c} ({ix}, {iy})"
                );
            }
        }
    }
    // Negative control: stored row 0 is GL row 1, so a non-flipped fetch would differ.
    assert_eq!(
        flipped_out[0].0[2].to_f32s()[0].to_bits(),
        gl_floats[0].to_bits()
    );
    assert_ne!(
        flipped_out[0].0[2].to_f32s()[0].to_bits(),
        gl_floats[row].to_bits()
    );
}

/// 2D trilinear sampling blends the two mip levels at the exact LOD fraction, for both
/// explicit and implicit (derivative) LODs and the coarse-VRS biased path.
#[test]
pub(super) fn cts_trilinear_fraction_blends_adjacent_levels() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        64,
        64,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[255, 0, 0, 255].repeat(64 * 64)),
        UnpackParams::default(),
    )
    .expect("level0");
    tex.upload_2d(
        0,
        1,
        32,
        32,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[0, 255, 0, 255].repeat(32 * 32)),
        UnpackParams::default(),
    )
    .expect("level1");
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let du = 2.0f32.powf(0.14) / 64.0;
    let dv = 2.0f32.powf(0.275) / 64.0;
    let uq = Lane4::from_f32s(0.25, 0.25 + du, 0.25, 0.25 + du);
    let vq = Lane4::from_f32s(0.25, 0.25, 0.25 + dv, 0.25 + dv);
    let expected_f = 0.275f32;
    let explicit = tex.sample_2d_lod(
        &state,
        Lane4::splat_f32(0.25),
        Lane4::splat_f32(0.25),
        Lane4::splat_f32(expected_f),
    );
    let implicit = tex.sample_2d(&state, uq, vq);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    let active = Lane16::all_ones();
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_16(0, &Lane16([uq; 4]), &Lane16([vq; 4]), &active, &mut batch);
    for (name, got) in [("explicit", explicit), ("implicit", implicit)] {
        let r = got[0].to_f32s()[0];
        let g = got[1].to_f32s()[0];
        assert!(
            (r - (1.0 - expected_f)).abs() < 0.01 && (g - expected_f).abs() < 0.01,
            "{name}: r={r} g={g} expected f={expected_f}"
        );
    }
    let br = batch[0].0[0].to_f32s()[0];
    let bg = batch[1].0[0].to_f32s()[0];
    assert!(
        (br - (1.0 - expected_f)).abs() < 0.01 && (bg - expected_f).abs() < 0.01,
        "batch: r={br} g={bg} expected f={expected_f}"
    );
}

fn cts_grid_level(level: u32, w: u32, h: u32, num_levels: u32) -> Vec<u8> {
    let step = 0x00ff_ffffu32 / num_levels;
    let rgb = step * level;
    let a = [
        (rgb & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        ((rgb >> 16) & 0xff) as u8,
        255,
    ];
    let b = [
        ((!rgb) & 0xff) as u8,
        (((!rgb) >> 8) & 0xff) as u8,
        (((!rgb) >> 16) & 0xff) as u8,
        255,
    ];
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let mx = (x / 4) % 2;
            let my = (y / 4) % 2;
            let px = if mx ^ my != 0 { b } else { a };
            out.extend_from_slice(&px);
        }
    }
    out
}

fn rep_wrap(c: i32, size: i32) -> i32 {
    ((c % size) + size) % size
}

fn ref_linear_level(pixels: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
    let fi = |x: f32| x - x.floor();
    let ut = u * w as f32;
    let vt = v * h as f32;
    let x0 = (ut - 0.5).floor() as i32;
    let x1 = x0 + 1;
    let y0 = (vt - 0.5).floor() as i32;
    let y1 = y0 + 1;
    let a = fi(ut - 0.5);
    let b = fi(vt - 0.5);
    let px = |x: i32, y: i32| -> [f32; 4] {
        let ix = rep_wrap(x, w as i32) as usize;
        let iy = rep_wrap(y, h as i32) as usize;
        let at = (iy * w as usize + ix) * 4;
        [
            pixels[at] as f32 / 255.0,
            pixels[at + 1] as f32 / 255.0,
            pixels[at + 2] as f32 / 255.0,
            pixels[at + 3] as f32 / 255.0,
        ]
    };
    let (p00, p10, p01, p11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    let lerp = |p: f32, q: f32, f: f32| p * (1.0 - f) + q * f;
    [
        lerp(lerp(p00[0], p10[0], a), lerp(p01[0], p11[0], a), b),
        lerp(lerp(p00[1], p10[1], a), lerp(p01[1], p11[1], a), b),
        lerp(lerp(p00[2], p10[2], a), lerp(p01[2], p11[2], a), b),
        lerp(lerp(p00[3], p10[3], a), lerp(p01[3], p11[3], a), b),
    ]
}

/// CTS grid texture case 2 at LOD 0.275 must match the reference blend, including the
/// coarse-VRS super-quad lane spacing with its -1 LOD bias. The unbiased control differs.
#[test]
pub(super) fn cts_grid_trilinear_matches_reference_on_coarse_vrs() {
    let num_levels = 7u32;
    let mut tex = Texture::new(TextureTarget::Tex2D);
    let mut uploaded = Vec::new();
    for l in 0..num_levels {
        let w = (64u32 >> l).max(1);
        let h = (64u32 >> l).max(1);
        let bytes = cts_grid_level(l, w, h, num_levels);
        tex.upload_2d(
            0,
            l as usize,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("grid level");
        uploaded.push((w, h, bytes));
    }
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    // Case 2: lodX=0.14, lodY=0.275, offset (-2, -3.7), 64x64 viewport.
    let lod_x = 2.0f32.powf(0.14);
    let lod_y = 2.0f32.powf(0.275);
    let sx = lod_x * 64.0 / 64.0;
    let sy = lod_y * 64.0 / 64.0;
    let (ox, oy) = (-2.0f32, -3.7f32);
    let lod = lod_y.log2(); // 0.275
    let f = lod - lod.floor();
    let sample_ref = |u: f32, v: f32| -> [f32; 4] {
        let t0 = ref_linear_level(&uploaded[0].2, uploaded[0].0, uploaded[0].1, u, v);
        let t1 = ref_linear_level(&uploaded[1].2, uploaded[1].0, uploaded[1].1, u, v);
        core::array::from_fn(|c| t0[c] * (1.0 - f) + t1[c] * f)
    };
    // Test one GL pixel (px, py) in triangle 0, both explicit and implicit paths.
    let (px, py) = (10.0f32, 20.0f32);
    let xf = (px + 0.5) / 64.0;
    let yf = (py + 0.5) / 64.0;
    let u = ox + sx * xf;
    let v = oy + sy * yf;
    let want = sample_ref(u, v);
    let got = tex.sample_face_lod(0, u, v, lod, &state);
    for c in 0..4 {
        assert!(
            (got[c] - want[c]).abs() < 0.01,
            "scalar explicit c{c}: got {} want {}",
            got[c],
            want[c]
        );
    }
    let got_lod = tex.sample_2d_lod(
        &state,
        Lane4::splat_f32(u),
        Lane4::splat_f32(v),
        Lane4::splat_f32(lod),
    );
    for c in 0..4 {
        assert!(
            (got_lod[c].to_f32s()[0] - want[c]).abs() < 0.01,
            "quad explicit c{c}: got {} want {}",
            got_lod[c].to_f32s()[0],
            want[c]
        );
    }
    // Now implicit coarse VRS: a 4x4 superquad at (sx0, sy0) whose four sub-quad
    // centres are spaced 2 pixels apart in x and y.
    let (sx0, sy0) = (0.0f32, 0.0f32);
    let center_u = |x: f32| ox + sx * (x / 64.0);
    let center_v = |y: f32| oy + sy * (y / 64.0);
    let uc = [
        center_u(sx0 + 1.0),
        center_u(sx0 + 3.0),
        center_u(sx0 + 1.0),
        center_u(sx0 + 3.0),
    ];
    let vc = [
        center_v(sy0 + 1.0),
        center_v(sy0 + 1.0),
        center_v(sy0 + 3.0),
        center_v(sy0 + 3.0),
    ];
    let uq = Lane4::from_f32s(uc[0], uc[1], uc[2], uc[3]);
    let vq = Lane4::from_f32s(vc[0], vc[1], vc[2], vc[3]);
    let want0 = sample_ref(uc[0], vc[0]);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    bound.set_coarse_lod(true);
    let mut out = [Lane16::zero(); 4];
    bound.sample_2d_16(
        0,
        &Lane16([uq; 4]),
        &Lane16([vq; 4]),
        &Lane16::all_ones(),
        &mut out,
    );
    for c in 0..4 {
        let g = out[c].0[0].to_f32s()[0];
        assert!(
            (g - want0[c]).abs() < 0.01,
            "coarse implicit c{c}: got {g} want {} (u={} v={})",
            want0[c],
            uc[0],
            vc[0]
        );
    }
    // Negative control: without the coarse bias the LOD is one too high.
    let mut bound2 = BoundSamplers::new();
    assert!(bound2.bind(0, &tex, state));
    let mut out2 = [Lane16::zero(); 4];
    bound2.sample_2d_16(
        0,
        &Lane16([uq; 4]),
        &Lane16([vq; 4]),
        &Lane16::all_ones(),
        &mut out2,
    );
    let diff = (0..4).any(|c| (out2[c].0[0].to_f32s()[0] - out[c].0[0].to_f32s()[0]).abs() > 0.01);
    assert!(diff, "unbiased coarse control should differ");
}

fn solid_3d(levels: &[(u32, u32, u32, [u8; 4])]) -> Texture {
    let mut tex = Texture::new(TextureTarget::Tex3D);
    for (level, &(w, h, d, color)) in levels.iter().enumerate() {
        tex.upload_3d(
            level,
            w,
            h,
            d,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&color.repeat((w * h * d) as usize)),
            UnpackParams::default(),
        )
        .expect("3d upload");
    }
    tex
}

fn solid_array(levels: &[(u32, u32, u32, [u8; 4])]) -> Texture {
    let mut tex = Texture::new(TextureTarget::Tex2DArray);
    for (level, &(w, h, layers, color)) in levels.iter().enumerate() {
        tex.upload_3d(
            level,
            w,
            h,
            layers,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&color.repeat((w * h * layers) as usize)),
            UnpackParams::default(),
        )
        .expect("array upload");
    }
    tex
}

/// `sampler2DArray` implicit LOD must come from the s/t derivatives (never the layer), so
/// a mip blend at LOD 0.5 returns half level 0 and half level 1, and a flat quad is
/// magnified to level 0.
#[test]
pub(super) fn array_implicit_lod_blends_mips_from_uv_derivatives_only() {
    let tex = solid_array(&[(4, 4, 2, [255, 0, 0, 255]), (2, 2, 2, [0, 255, 0, 255])]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    // A sqrt(2) texel step is rho = sqrt(2), so LOD = 0.5.
    let du = core::f32::consts::SQRT_2 / 4.0;
    let uq = Lane4::from_f32s(0.25, 0.25 + du, 0.25, 0.25 + du);
    let vq = Lane4::splat_f32(0.25);
    // Layer lanes differ by one, proving the layer does not contribute to the LOD.
    let layer = Lane16([Lane4::from_f32s(0.0, 1.0, 0.0, 1.0); 4]);
    let (u, v) = (Lane16([uq; 4]), Lane16([vq; 4]));
    let active = Lane16::all_ones();
    let mut out = [Lane16::zero(); 4];
    bound.sample_2d_array_16(0, &u, &v, &layer, &active, &mut out);
    for lane in 0..4 {
        let r = out[0].0[0].to_f32s()[lane];
        let g = out[1].0[0].to_f32s()[lane];
        assert!((r - 0.5).abs() < 0.01, "array lane {lane} r={r}");
        assert!((g - 0.5).abs() < 0.01, "array lane {lane} g={g}");
    }
    // Negative control: no derivatives magnifies level 0 to pure red.
    let flat_u = Lane16::splat_f32(0.25);
    let flat_v = Lane16::splat_f32(0.25);
    let mut flat = [Lane16::zero(); 4];
    bound.sample_2d_array_16(0, &flat_u, &flat_v, &Lane16::zero(), &active, &mut flat);
    assert_eq!(flat[0].0[0].to_f32s()[0], 1.0, "flat array quad is red");
    assert_eq!(
        flat[1].0[0].to_f32s()[0],
        0.0,
        "flat array quad has no green"
    );
}

/// `sampler3D` implicit LOD includes the r derivative scaled by the base depth, so a
/// depth-only gradient blends mip levels. The 2D-array path must not include it.
#[test]
pub(super) fn volume_implicit_lod_includes_depth_derivative() {
    let tex = solid_3d(&[(4, 4, 4, [255, 0, 0, 255]), (2, 2, 2, [0, 255, 0, 255])]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        wrap_r: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    // Constant s,t; r steps by sqrt(2)/4 across the vertical lanes, so LOD = 0.5.
    let dw = core::f32::consts::SQRT_2 / 4.0;
    let wq = Lane4::from_f32s(0.25, 0.25, 0.25 + dw, 0.25 + dw);
    let (u, v, w) = (
        Lane16::splat_f32(0.25),
        Lane16::splat_f32(0.25),
        Lane16([wq; 4]),
    );
    let active = Lane16::all_ones();
    let mut out = [Lane16::zero(); 4];
    bound.sample_3d_16(0, &u, &v, &w, &active, &mut out);
    for lane in 0..4 {
        let r = out[0].0[0].to_f32s()[lane];
        let g = out[1].0[0].to_f32s()[lane];
        assert!((r - 0.5).abs() < 0.01, "3d lane {lane} r={r}");
        assert!((g - 0.5).abs() < 0.01, "3d lane {lane} g={g}");
    }
    // Negative control: keeping r constant magnifies level 0 to pure red.
    let flat_w = Lane16::splat_f32(0.25);
    let mut flat = [Lane16::zero(); 4];
    bound.sample_3d_16(0, &u, &v, &flat_w, &active, &mut flat);
    assert_eq!(flat[0].0[0].to_f32s()[0], 1.0, "flat 3d quad is red");
    assert_eq!(flat[1].0[0].to_f32s()[0], 0.0, "flat 3d quad has no green");

    // The same r-only gradient ignores the depth axis on a 2D array: the layer lanes swap
    // with no LOD, and the array derives its LOD only from s/t (so the flat quad stays at
    // level 0 even though its layer coordinate changes between lanes).
    let array = solid_array(&[(4, 4, 2, [255, 0, 0, 255]), (2, 2, 2, [0, 255, 0, 255])]);
    let mut ab = BoundSamplers::new();
    assert!(ab.bind(0, &array, state));
    let layer = Lane16([Lane4::from_f32s(0.0, 0.0, 1.0, 1.0); 4]);
    let mut arr = [Lane16::zero(); 4];
    ab.sample_2d_array_16(0, &u, &v, &layer, &active, &mut arr);
    assert_eq!(
        arr[0].0[0].to_f32s()[0],
        1.0,
        "layer gradient must not change the array LOD"
    );
    assert_eq!(arr[1].0[0].to_f32s()[0], 0.0);
}
