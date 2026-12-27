// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Rounds a bilinear fraction to the `0..=256` fixed-point weight of the TMU formula.
pub(super) fn fixed_weight(f: f32) -> i16 {
    ((f * 256.0 + 0.5) as i32).clamp(0, 256) as i16
}

/// Builds the target's weight vector from four fixed-point weights.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) fn weight4(a: i32, b: i32, c: i32, d: i32) -> Weight4 {
    core::arch::wasm32::i32x4(a, b, c, d)
}
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) fn weight4(a: i32, b: i32, c: i32, d: i32) -> Weight4 {
    [a, b, c, d]
}

pub(super) fn upload_rgba8(width: u32, height: u32, bytes: &[u8]) -> Texture {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        width,
        height,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(bytes),
        UnpackParams::default(),
    )
    .expect("upload");
    tex
}

/// Builds a `width x height` RGBA8 texture with `r = x * 64`, `g = y * 64`.
pub(super) fn gradient(width: u32, height: u32) -> Texture {
    let mut bytes = Vec::new();
    for y in 0..height {
        for x in 0..width {
            bytes.extend_from_slice(&[(x * 64) as u8, (y * 64) as u8, 0, 255]);
        }
    }
    upload_rgba8(width, height, &bytes)
}

pub(super) fn nearest_state(wrap_s: WrapMode) -> SamplerState {
    SamplerState {
        min_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::None,
        mag_filter: FilterMode::Nearest,
        wrap_s,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    }
}

pub(super) fn sample(tex: &Texture, state: &SamplerState, u: f32, v: f32) -> [f32; 4] {
    let out = tex.sample_2d_lod(
        state,
        Lane4::splat_f32(u),
        Lane4::splat_f32(v),
        Lane4::zero(),
    );
    [
        out[0].to_f32s()[0],
        out[1].to_f32s()[0],
        out[2].to_f32s()[0],
        out[3].to_f32s()[0],
    ]
}

/// Two uniform RGBA8 levels, red at level 0 and green at level 1, so the sampled colour
/// names the selected mip level exactly.
pub(super) fn two_level_texture() -> Texture {
    let mut tex = upload_rgba8(8, 8, &[255, 0, 0, 255].repeat(64));
    tex.faces[0].push(MipLevel {
        width: 4,
        height: 4,
        depth: 1,
        format: TexFormat::Rgba8,
        data: TexelData::U8(Rc::new([0, 255, 0, 255].repeat(16))),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
    tex
}

/// Reads quad 0 of a 16-wide colour back as four f32 channels.
pub(super) fn quad0(out: &[Lane16; 4]) -> [f32; 4] {
    let c = quad_color(out, 0);
    [
        c[0].to_f32s()[0],
        c[1].to_f32s()[0],
        c[2].to_f32s()[0],
        c[3].to_f32s()[0],
    ]
}

#[test]
pub(super) fn coarse_lod_matches_a_2x2_quad_and_the_unbiased_control_is_one_level_high() {
    let tex = two_level_texture();
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    // 1-pixel spacing: du/dx is one texel over the 8-texel axis, so the LOD is exactly 0.
    let exact_u = Lane4::from_f32s(0.0, 0.125, 0.0, 0.125);
    let exact_v = Lane4::from_f32s(0.0, 0.0, 0.125, 0.125);
    // 2-pixel spacing: the same slope sampled twice as far apart doubles rho.
    let coarse_u = Lane4::from_f32s(0.0, 0.25, 0.0, 0.25);
    let coarse_v = Lane4::from_f32s(0.0, 0.0, 0.25, 0.25);
    assert_eq!(state.implicit_lod(exact_u, exact_v, 8, 8), 0.0);
    assert_eq!(state.implicit_lod(coarse_u, coarse_v, 8, 8), 1.0);
    let mut coarse_state = state;
    coarse_state.lod_bias = SUPER_QUAD_LOD_BIAS;
    assert_eq!(coarse_state.implicit_lod(coarse_u, coarse_v, 8, 8), 0.0);

    let mut exact_bound = BoundSamplers::new();
    assert!(exact_bound.bind(0, &tex, state));
    let mut coarse_bound = BoundSamplers::new();
    assert!(coarse_bound.bind(0, &tex, state));
    coarse_bound.set_coarse_lod(true);
    let active = Lane16::all_ones();
    let lane16 = |u: Lane4, v: Lane4| (Lane16([u; 4]), Lane16([v; 4]));
    let mut exact_out = [Lane16::zero(); 4];
    let mut biased_out = [Lane16::zero(); 4];
    let mut control_out = [Lane16::zero(); 4];
    let (eu, ev) = lane16(exact_u, exact_v);
    exact_bound.sample_2d_16(0, &eu, &ev, &active, &mut exact_out);
    let (cu, cv) = lane16(coarse_u, coarse_v);
    coarse_bound.sample_2d_16(0, &cu, &cv, &active, &mut biased_out);
    // Negative control: the same coarse centres without the -1 bias pick level 1.
    exact_bound.sample_2d_16(0, &cu, &cv, &active, &mut control_out);
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    assert_eq!(quad0(&exact_out), red);
    assert_eq!(
        quad0(&biased_out),
        red,
        "coarse bias must land on the exact level"
    );
    assert_eq!(
        quad0(&control_out),
        green,
        "without -1 the control is one level high"
    );
}

/// A mipmapped cube quad with 2-pixel lane spacing selects the same level as the exact
/// 2x2 directions once the coarse bias is applied; without it the control is one high.
#[test]
pub(super) fn coarse_cube_lod_matches_a_2x2_quad_and_the_unbiased_control_is_one_level_high() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        tex.upload_2d(
            face,
            0,
            8,
            8,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255, 0, 0, 255].repeat(64)),
            UnpackParams::default(),
        )
        .expect("cube upload");
        tex.faces[face].push(MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new([0, 255, 0, 255].repeat(16))),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        });
    }
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::Nearest,
        ..SamplerState::default()
    };
    // Face +X maps `s = (1 - z) / 2` and `t = (1 - y) / 2`, so these directions move one
    // texel over the 8-texel face at 1-pixel spacing and two at 2-pixel spacing.
    let dirs = |y: [f32; 4], z: [f32; 4]| {
        (
            Lane16([Lane4::splat_f32(1.0); 4]),
            Lane16([Lane4::from_f32s(y[0], y[1], y[2], y[3]); 4]),
            Lane16([Lane4::from_f32s(z[0], z[1], z[2], z[3]); 4]),
        )
    };
    let (ex, ey, ez) = dirs(
        [-0.125, -0.125, 0.125, 0.125],
        [-0.125, 0.125, -0.125, 0.125],
    );
    let (cx, cy, cz) = dirs([-0.25, -0.25, 0.25, 0.25], [-0.25, 0.25, -0.25, 0.25]);
    let active = Lane16::all_ones();
    let mut exact_bound = BoundSamplers::new();
    assert!(exact_bound.bind(0, &tex, state));
    let mut coarse_bound = BoundSamplers::new();
    assert!(coarse_bound.bind(0, &tex, state));
    coarse_bound.set_coarse_lod(true);
    let mut exact_out = [Lane16::zero(); 4];
    let mut biased_out = [Lane16::zero(); 4];
    let mut control_out = [Lane16::zero(); 4];
    exact_bound.sample_cube_16(0, &ex, &ey, &ez, &active, &mut exact_out);
    coarse_bound.sample_cube_16(0, &cx, &cy, &cz, &active, &mut biased_out);
    exact_bound.sample_cube_16(0, &cx, &cy, &cz, &active, &mut control_out);
    let red = [1.0, 0.0, 0.0, 1.0];
    let green = [0.0, 1.0, 0.0, 1.0];
    assert_eq!(quad0(&exact_out), red);
    assert_eq!(
        quad0(&biased_out),
        red,
        "coarse bias must land on the exact level"
    );
    assert_eq!(
        quad0(&control_out),
        green,
        "without -1 the control is one level high"
    );
}

#[test]
pub(super) fn any_mip_or_dual_filter_flags_mipmaps_and_split_filters() {
    let tex = gradient(4, 4);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, SamplerState::default()));
    assert!(
        !bound.any_mip_or_dual_filter(),
        "equal filters and no mip need no lanes"
    );
    assert!(bound.bind(
        0,
        &tex,
        SamplerState {
            mip_filter: MipFilterMode::Nearest,
            ..SamplerState::default()
        }
    ));
    assert!(
        bound.any_mip_or_dual_filter(),
        "a mip chain reads lane derivatives"
    );
    assert!(bound.bind(
        0,
        &tex,
        SamplerState {
            min_filter: FilterMode::Nearest,
            ..SamplerState::default()
        }
    ));
    assert!(
        bound.any_mip_or_dual_filter(),
        "a split filter pair reads lane derivatives"
    );
}

pub(super) fn red_u8(c: [f32; 4]) -> u32 {
    (c[0] * 255.0).round() as u32
}

/// One `sample_2d_shadow_16` result for lane 0 at a splatted coordinate.
pub(super) fn shadow_at(bound: &BoundSamplers<'_>, u: f32, v: f32, ref_z: f32) -> f32 {
    bound
        .sample_2d_shadow_16(
            0,
            &Lane16::splat_f32(u),
            &Lane16::splat_f32(v),
            &Lane16::splat_f32(ref_z),
            &Lane16::all_ones(),
        )
        .to_array()[0]
}

/// One 8-bit step: the most a fixed-point bilinear tap can differ from the f32 blend.
pub(super) const FIXED_STEP: f32 = 1.0 / 255.0;

/// Compares a U8 fast-path lane with the f32 reference; `tol` is `0.0` where it is exact.
pub(super) fn assert_close(got: f32, want: f32, tol: f32, case: &str) {
    assert!(
        (got - want).abs() <= tol,
        "{case}: {got} vs {want} (tolerance {tol})"
    );
}

pub(super) fn assert_texel(actual: [f32; 4], expected: [u8; 4]) {
    for i in 0..4 {
        let want = expected[i] as f32 / 255.0;
        assert!(
            (actual[i] - want).abs() < 1e-3,
            "channel {i}: {} vs {want}",
            actual[i]
        );
    }
}

#[test]
pub(super) fn sample_2d_16_matches_per_quad_sample_2d_for_pot_npot_and_mipmapped() {
    let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.23));
    let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 2.0) * 0.17));
    let lod = Lane16::from_array(core::array::from_fn(|i| i as f32 * 0.2 - 1.0));
    let active = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(9.0));
    for (w, h) in [(4, 4), (3, 3), (1, 1)] {
        for mip in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            let mut tex = gradient(w, h);
            if mip != MipFilterMode::None {
                tex.generate_mipmaps();
            }
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                let state = SamplerState {
                    mip_filter: mip,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let mut batch = [Lane16::splat_f32(7.0); 4];
                let mut batch_lod = [Lane16::splat_f32(7.0); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                for q in 0..4 {
                    let expected = if active.0[q].any_true() {
                        bound.sample_2d(0, u.0[q], v.0[q])
                    } else {
                        [Lane4::zero(); 4]
                    };
                    let expected_lod = if active.0[q].any_true() {
                        bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q])
                    } else {
                        [Lane4::zero(); 4]
                    };
                    for c in 0..4 {
                        assert_eq!(
                            batch[c].0[q].to_bits(),
                            expected[c].to_bits(),
                            "{w} {h} {mip:?} {wrap:?} q{q} c{c} u={:?} v={:?}",
                            u.0[q].to_f32s(),
                            v.0[q].to_f32s()
                        );
                        assert_eq!(batch_lod[c].0[q].to_bits(), expected_lod[c].to_bits());
                    }
                }
            }
        }
    }
}

#[test]
pub(super) fn mipmapped_batches_match_quad_sampling_for_lod_and_edge_cases() {
    let mut tex = gradient(8, 8);
    tex.generate_mipmaps();
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero()),
        Lane4::zero(),
        Lane4::all_ones(),
    ]);
    for mip in [MipFilterMode::Nearest, MipFilterMode::Linear] {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(
            0,
            &tex,
            SamplerState {
                mip_filter: mip,
                ..SamplerState::default()
            }
        ));
        for scale in [0.01, 0.25, 0.36, 0.8, -1.0] {
            let u = Lane16::from_array(core::array::from_fn(|i| {
                let s = if scale < 0.0 {
                    [0.01, 0.25, 0.36, 0.8][i / 4]
                } else {
                    scale
                };
                (i % 4) as f32 * s
            }));
            let v = Lane16::from_array(core::array::from_fn(|i| (i / 4) as f32 * 0.13));
            for values in [
                [0.0; 16],
                [1.2; 16],
                [1.5; 16],
                core::array::from_fn(|i| (i / 4) as f32 * 0.8),
                core::array::from_fn(|i| if i % 4 == 0 { f32::NAN } else { 1.2 }),
            ] {
                let lod = Lane16::from_array(values);
                let mut batch = [Lane16::zero(); 4];
                let mut batch_lod = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
                for q in 0..4 {
                    let (expected, expected_lod) = if active.0[q].any_true() {
                        (
                            bound.sample_2d(0, u.0[q], v.0[q]),
                            bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                        )
                    } else {
                        ([Lane4::zero(); 4], [Lane4::zero(); 4])
                    };
                    for c in 0..4 {
                        assert_eq!(
                            batch[c].0[q].to_bits(),
                            expected[c].to_bits(),
                            "{mip:?} {scale} q={q} c={c}"
                        );
                        assert_eq!(
                            batch_lod[c].0[q].to_bits(),
                            expected_lod[c].to_bits(),
                            "{mip:?} {scale} q={q} c={c} lod={values:?}"
                        );
                    }
                }
            }
        }
        let u = Lane16::from_array(core::array::from_fn(|i| match i % 4 {
            0 => f32::INFINITY,
            1 => f32::NAN,
            _ => 0.25,
        }));
        let v = Lane16::splat_f32(0.25);
        let lod = Lane16::splat_f32(0.0);
        let mut batch = [Lane16::zero(); 4];
        let mut batch_lod = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut batch);
        bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch_lod);
        for q in 0..4 {
            let expected = if active.0[q].any_true() {
                bound.sample_2d(0, u.0[q], v.0[q])
            } else {
                [Lane4::zero(); 4]
            };
            let expected_lod = if active.0[q].any_true() {
                bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q])
            } else {
                [Lane4::zero(); 4]
            };
            for c in 0..4 {
                assert_eq!(batch[c].0[q].to_bits(), expected[c].to_bits());
                assert_eq!(batch_lod[c].0[q].to_bits(), expected_lod[c].to_bits());
            }
        }
    }
}

#[test]
pub(super) fn trilinear_batch_matches_independently_uploaded_mip_levels() {
    let active = Lane16::all_ones();
    let u = Lane16::from_array(core::array::from_fn(|i| {
        (i % 4) as f32 * [0.01, 0.09, 0.18, 0.8][i / 4]
    }));
    let v = Lane16::from_array(core::array::from_fn(|i| (i / 4) as f32 * 0.13));
    for replacement in [
        MipLevel {
            width: 3,
            height: 2,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new((0..24).map(|i| i * 10).collect())),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
        MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(Rc::new(vec![0.25; 64])),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
        MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new(vec![128; 12])),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
        MipLevel {
            width: 0,
            height: 0,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new(vec![])),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
    ] {
        let mut tex = gradient(8, 8);
        tex.generate_mipmaps();
        tex.faces[0][1] = replacement;
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            let state = SamplerState {
                mip_filter: MipFilterMode::Linear,
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
            for q in 0..4 {
                let expected = if active.0[q].any_true() {
                    bound.sample_2d(0, u.0[q], v.0[q])
                } else {
                    [Lane4::zero(); 4]
                };
                for c in 0..4 {
                    assert_eq!(
                        batch[c].0[q].to_bits(),
                        expected[c].to_bits(),
                        "{wrap:?} q={q} c={c}"
                    );
                }
            }
        }
    }
}

#[test]
pub(super) fn sample_cube_16_matches_per_quad_sample_cube() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        tex.upload_2d(
            face,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[face as u8 * 30; 16]),
            UnpackParams::default(),
        )
        .expect("cube upload");
    }
    tex.generate_mipmaps();
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(
        0,
        &tex,
        SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        }
    ));
    let x = Lane16::from_array(core::array::from_fn(|i| {
        if i < 4 {
            1.0
        } else {
            (i as f32 - 7.5) * 0.3
        }
    }));
    let y = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 5.0) * 0.2));
    let z = Lane16::splat_f32(0.7);
    let active = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(10.0));
    let mut batch = [Lane16::zero(); 4];
    bound.sample_cube_16(0, &x, &y, &z, &active, &mut batch);
    for q in 0..4 {
        let expected = if active.0[q].any_true() {
            bound.sample_cube(0, x.0[q], y.0[q], z.0[q])
        } else {
            [Lane4::zero(); 4]
        };
        for c in 0..4 {
            assert_eq!(batch[c].0[q].to_bits(), expected[c].to_bits());
        }
    }
}

/// 16-wide POT cube sampling matches the 4-wide path for same-face and cross-face quads.
#[test]
pub(super) fn sample_cube_16_pot_same_and_cross_face_matches_per_quad() {
    let non_mip = textured_cube(8);
    let mip = mipmapped_cube(8);
    let mut quads = Vec::new();
    for face in [0usize, 2, 4] {
        quads.push(face_quad(face, -0.3, -0.2, 0.4, 0.4));
    }
    quads.push(([1.0, 0.2, 1.0, 0.3], [0.2, 1.0, 0.3, 1.0], [0.1; 4]));
    let xs = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].0[i % 4]));
    let ys = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].1[i % 4]));
    let zs = Lane16::from_array(core::array::from_fn(|i| quads[i / 4].2[i % 4]));
    let active = Lane16::all_ones();
    let states = [
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
    ];
    for tex in [&non_mip, &mip] {
        for state in states {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_cube_16(0, &xs, &ys, &zs, &active, &mut batch);
            for q in 0..4 {
                let expected = bound.sample_cube(0, xs.0[q], ys.0[q], zs.0[q]);
                for c in 0..4 {
                    assert_eq!(
                        batch[c].0[q].to_bits(),
                        expected[c].to_bits(),
                        "{state:?} q{q} c{c}"
                    );
                }
            }
        }
    }
}

#[test]
pub(super) fn batch_sampling_preserves_empty_and_short_texture_behavior() {
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::zero(),
        Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero()),
        Lane4::all_ones(),
    ]);
    let u = Lane16::from_array(core::array::from_fn(|i| match i {
        0 => f32::INFINITY,
        1 => f32::NEG_INFINITY,
        2 => f32::NAN,
        3 => f32::MAX,
        _ => i as f32 * 0.13,
    }));
    let v = Lane16::splat_f32(0.25);
    let empty = Texture::new(TextureTarget::Tex2D);
    let mut short = gradient(4, 4);
    short.faces[0][0].data = TexelData::U8(Rc::new(vec![128; 12]));
    let mut float = gradient(4, 4);
    float.faces[0][0].data = TexelData::F32(Rc::new(vec![0.5; 64]));
    let pot = gradient(4, 4);
    let npot = gradient(3, 3);
    for (name, tex) in [
        ("empty", &empty),
        ("short", &short),
        ("float", &float),
        ("pot", &pot),
        ("npot", &npot),
    ] {
        for state in [
            SamplerState::default(),
            SamplerState {
                min_filter: FilterMode::Nearest,
                ..SamplerState::default()
            },
            SamplerState {
                wrap_s: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                wrap_s: WrapMode::MirroredRepeat,
                ..SamplerState::default()
            },
        ] {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            for slot in [0, 1] {
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(slot, &u, &v, &active, &mut batch);
                for q in 0..4 {
                    let expected = if active.0[q].any_true() {
                        bound.sample_2d(slot, u.0[q], v.0[q])
                    } else {
                        [Lane4::zero(); 4]
                    };
                    for c in 0..4 {
                        assert_eq!(
                            batch[c].0[q].to_bits(),
                            expected[c].to_bits(),
                            "{name} {state:?} slot {slot} q{q} c{c}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
pub(super) fn wrap_modes_repeat_clamp_mirror() {
    let tex = gradient(4, 4);
    let repeat = nearest_state(WrapMode::Repeat);
    assert_eq!(red_u8(sample(&tex, &repeat, 1.25, 0.1)), 64);
    assert_eq!(red_u8(sample(&tex, &repeat, -0.25, 0.1)), 192);

    let clamp = nearest_state(WrapMode::ClampToEdge);
    assert_eq!(red_u8(sample(&tex, &clamp, 1.25, 0.1)), 192);
    assert_eq!(red_u8(sample(&tex, &clamp, -0.25, 0.1)), 0);

    let mirror = nearest_state(WrapMode::MirroredRepeat);
    assert_eq!(red_u8(sample(&tex, &mirror, 1.25, 0.1)), 128);
    assert_eq!(red_u8(sample(&tex, &mirror, -0.25, 0.1)), 0);

    let npot = gradient(3, 3);
    assert_eq!(red_u8(sample(&npot, &repeat, 1.5, 0.1)), 64);
    assert_eq!(red_u8(sample(&npot, &repeat, -0.25, 0.1)), 128);
}

#[test]
pub(super) fn gl_enum_decoding() {
    assert_eq!(WrapMode::from_gl(0x2901), Some(WrapMode::Repeat));
    assert_eq!(WrapMode::from_gl(0x812F), Some(WrapMode::ClampToEdge));
    assert_eq!(WrapMode::from_gl(0x8370), Some(WrapMode::MirroredRepeat));
    assert_eq!(WrapMode::from_gl(0x1234), None);
    assert_eq!(TexFormat::from_gl(0x881A), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x8229), Some(TexFormat::R8));
    assert_eq!(
        TexDataType::from_gl(0x8363),
        Some(TexDataType::UnsignedShort565)
    );
    assert_eq!(TexFormat::Rgba8.channels(), 4);
    assert_eq!(TexFormat::LuminanceAlpha8.channels(), 2);
    assert!(TexFormat::Rgba32F.is_float());
    assert!(!TexFormat::Rgb8.is_float());

    let mut state = SamplerState::default();
    assert_eq!(state.min_filter, FilterMode::Linear);
    assert_eq!(state.mip_filter, MipFilterMode::None);
    assert_eq!(state.wrap_s, WrapMode::Repeat);
    assert!(state.set_min_gl(0x2703));
    assert_eq!(state.min_filter, FilterMode::Linear);
    assert_eq!(state.mip_filter, MipFilterMode::Linear);
    assert!(state.set_mag_gl(0x2600));
    assert_eq!(state.mag_filter, FilterMode::Nearest);
    assert!(state.set_wrap_s_gl(0x812F));
    assert_eq!(state.wrap_s, WrapMode::ClampToEdge);
    assert!(state.set_wrap_t_gl(0x8370));
    assert_eq!(state.wrap_t, WrapMode::MirroredRepeat);
    assert!(!state.set_min_gl(0));
}

#[test]
pub(super) fn upload_alpha8_rgb8_rgba8() {
    let mut alpha = Texture::new(TextureTarget::Tex2D);
    alpha
        .upload_2d(
            0,
            0,
            2,
            1,
            TexFormat::Alpha8,
            TexDataType::UnsignedByte,
            Some(&[255, 128]),
            UnpackParams::default(),
        )
        .expect("alpha8");
    let (w, h, data) = alpha.copy_rgba8(0, 0).expect("level 0");
    assert_eq!((w, h), (2, 1));
    assert_eq!(data, vec![0, 0, 0, 255, 0, 0, 0, 128]);

    let rgba = upload_rgba8(1, 1, &[10, 20, 30, 40]);
    assert_eq!(
        rgba.copy_rgba8(0, 0).expect("level 0").2,
        vec![10, 20, 30, 40]
    );

    let mut rgb = Texture::new(TextureTarget::Tex2D);
    rgb.upload_2d(
        0,
        0,
        1,
        1,
        TexFormat::Rgb8,
        TexDataType::UnsignedByte,
        Some(&[1, 2, 3]),
        UnpackParams::default(),
    )
    .expect("rgb8");
    assert_eq!(rgb.copy_rgba8(0, 0).expect("level 0").2, vec![1, 2, 3, 255]);
}

#[test]
pub(super) fn upload_rgba16f_half_float() {
    let half_bits: [u16; 4] = [0x3C00, 0x0000, 0x3800, 0x4000];
    let mut bytes = Vec::new();
    for bits in half_bits {
        bytes.extend_from_slice(&bits.to_le_bytes());
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        1,
        1,
        TexFormat::Rgba16F,
        TexDataType::HalfFloat,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("rgba16f");
    assert!(tex.is_float);
    assert_eq!(f16_to_f32(0x3C00), 1.0);
    assert_eq!(f16_to_f32(0x3800), 0.5);
    assert_eq!(f16_to_f32(0x4000), 2.0);
    assert_eq!(
        tex.copy_rgba8(0, 0).expect("level 0").2,
        vec![255, 0, 128, 255]
    );
}

#[test]
pub(super) fn f16_conversion_roundtrips_every_non_nan_bit_pattern() {
    for bits in 0u16..=u16::MAX {
        let f = f16_to_f32(bits);
        let back = f32_to_f16(f);
        let exp = (bits >> 10) & 0x1f;
        let mant = bits & 0x03ff;
        if exp == 0x1f && mant != 0 {
            assert!(f16_to_f32(back).is_nan(), "NaN {bits:#06x} -> {back:#06x}");
        } else {
            assert_eq!(back, bits, "half {bits:#06x} -> {f:?} -> {back:#06x}");
        }
    }
    assert_eq!(f32_to_f16(0.0), 0x0000);
    assert_eq!(f32_to_f16(-0.0), 0x8000);
    assert_eq!(f32_to_f16(f32::INFINITY), 0x7c00);
    assert_eq!(f32_to_f16(f32::NEG_INFINITY), 0xfc00);
    assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
    assert_eq!(
        f32_to_f16(1.0 + 2.0f32.powi(-11)),
        0x3c00,
        "tie to even mantissa"
    );
    assert_eq!(
        f32_to_f16(1.0 + 3.0 * 2.0f32.powi(-11)),
        0x3c02,
        "odd tie rounds up"
    );
    assert_eq!(f32_to_f16(65519.0), 0x7bff);
    assert_eq!(
        f32_to_f16(65520.0),
        0x7c00,
        "overflow tie rounds to infinity"
    );
    assert_eq!(f32_to_f16(2.0f32.powi(-24)), 0x0001, "min subnormal");
    assert_eq!(
        f32_to_f16(2.0f32.powi(-25)),
        0x0000,
        "half min subnormal ties to zero"
    );
}

#[test]
pub(super) fn f16_to_f32_x4_matches_scalar_for_every_half_bit_pattern() {
    for base in (0..=0xffffu32).step_by(4) {
        let h = [
            base as u16,
            (base + 1) as u16,
            (base + 2) as u16,
            (base + 3) as u16,
        ];
        let got = f16_to_f32_x4(h).to_bits();
        for i in 0..4 {
            let want = f16_to_f32(h[i]);
            assert_eq!(got[i], want.to_bits(), "half {:#06x}", h[i]);
        }
    }
}

/// Every half pattern is finite or Inf/NaN in exactly the expected counts and the
/// 4-wide decoder matches scalar for all 63,488 finite and all 2,048 special values.
#[test]
pub(super) fn f16_decode_classifies_all_finite_and_special_halves() {
    let (mut finite, mut special) = (0usize, 0usize);
    for h in 0..=0xffffu16 {
        let want = f16_to_f32(h);
        let is_special = h & 0x7c00 == 0x7c00;
        if is_special {
            special += 1;
            assert!(want.is_infinite() || want.is_nan(), "special {h:#06x}");
        } else {
            finite += 1;
            assert!(want.is_finite(), "finite {h:#06x}");
        }
        let got = f16_to_f32_x4([h; 4]).to_f32s();
        for (l, g) in got.iter().enumerate() {
            assert_eq!(g.to_bits(), want.to_bits(), "half {h:#06x} lane {l}");
        }
    }
    assert_eq!(finite, 63_488);
    assert_eq!(special, 2_048);
}

/// The branchless finite texel decode matches scalar for every finite half (including
/// signed zero and all subnormals) and flags every Inf/NaN lane through `special_acc`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[test]
pub(super) fn f16_finite_texel_covers_finite_halves_and_flags_inf_nan() {
    for h in 0..=0xffffu16 {
        let (got, acc) = f16_finite_texel([h; 4], i32x4_splat(0));
        let is_special = h & 0x7c00 == 0x7c00;
        assert_eq!(
            i8x16_bitmask(acc) != 0,
            is_special,
            "special flag half {h:#06x}"
        );
        if !is_special {
            let want = f16_to_f32(h).to_bits();
            for (l, bits) in got.to_bits().iter().enumerate() {
                assert_eq!(*bits, want, "half {h:#06x} lane {l}");
            }
        }
    }
    // One Inf/NaN lane flags the batch while the finite lanes still decode exactly.
    for special in [0x7c00u16, 0xfc00, 0x7e00, 0xffff] {
        let (got, acc) = f16_finite_texel([0x0001, 0x8000, 0x3c00, special], i32x4_splat(0));
        assert_ne!(i8x16_bitmask(acc), 0, "mixed special {special:#06x}");
        for (l, h) in [0x0001u16, 0x8000, 0x3c00].into_iter().enumerate() {
            assert_eq!(
                got.to_bits()[l],
                f16_to_f32(h).to_bits(),
                "mixed finite lane {l} {h:#06x}"
            );
        }
    }
}

#[test]
pub(super) fn f32_to_f16_x4_matches_scalar_across_edge_and_half_values() {
    let mut values = vec![
        0.0f32,
        -0.0,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::from_bits(0x007f_ffff),
        2.0f32.powi(-24),
        -2.0f32.powi(-24),
        2.0f32.powi(-25),
        2.0f32.powi(-26),
        2.0f32.powi(-14),
        2.0f32.powi(-15),
        0.5,
        1.0,
        1.5,
        -1.0,
        -1.5,
        65504.0,
        65519.0,
        65520.0,
        65536.0,
        f32::MAX,
        f32::MIN,
        -65504.0,
        -65520.0,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        -f32::NAN,
        f32::from_bits(0x7fc0_0001),
        f32::from_bits(0xffc0_0001),
        1.0 + 2.0f32.powi(-11),
        1.0 + 3.0 * 2.0f32.powi(-11),
        1.0 - 2.0f32.powi(-11),
        1.0 - 2.0f32.powi(-12),
    ];
    for bits in 0..=0xffffu32 {
        values.push(f16_to_f32(bits as u16));
    }
    let mut state = 0x1234_5678u32;
    for _ in 0..4096 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        values.push(f32::from_bits(state));
    }
    for chunk in values.chunks(4) {
        let mut v = [0.0f32; 4];
        v[..chunk.len()].copy_from_slice(chunk);
        let got = f32_to_f16_x4(v);
        for (i, &value) in chunk.iter().enumerate() {
            assert_eq!(
                got[i],
                f32_to_f16(value),
                "f32 bits {:#010x}",
                value.to_bits()
            );
        }
    }
}

#[test]
pub(super) fn f32_to_f16_x4_and_encode_flipped_match_scalar_at_every_boundary() {
    let mut values: Vec<f32> = Vec::new();
    let mut push = |bits: u32| {
        values.push(f32::from_bits(bits));
        values.push(f32::from_bits(bits | 0x8000_0000));
    };
    for bits in 0x387f_f000u32..=0x3880_1000 {
        push(bits);
    }
    for bits in 0x477f_e000u32..=0x4780_1000 {
        push(bits);
    }
    for bits in 0x32ff_f000u32..=0x3300_1000 {
        push(bits);
    }
    for h in 0u16..=u16::MAX {
        let bits = f16_to_f32(h).to_bits();
        values.push(f32::from_bits(bits));
        values.push(f32::from_bits(bits ^ 0x8000_0000));
    }
    for exp in [113u32, 127, 142] {
        for base in [0u32, 0x7fe000] {
            for low in 0..0x2000u32 {
                let bits = (exp << 23) | base | low;
                values.push(f32::from_bits(bits));
                values.push(f32::from_bits(bits | 0x8000_0000));
            }
        }
    }
    for chunk in values.chunks(4) {
        let mut v = [0.0f32; 4];
        v[..chunk.len()].copy_from_slice(chunk);
        let got = f32_to_f16_x4(v);
        for (i, &value) in chunk.iter().enumerate() {
            assert_eq!(
                got[i],
                f32_to_f16(value),
                "f32 bits {:#010x}",
                value.to_bits()
            );
        }
    }
    assert_eq!(f32_to_f16(f32::from_bits(0x477f_efff)), 0x7bff);
    assert_eq!(f32_to_f16(f32::from_bits(0x477f_f000)), 0x7c00);
    assert_eq!(f32_to_f16(f32::from_bits(0x3880_0000)), 0x0400);
    assert_eq!(f32_to_f16(-0.0), 0x8000);

    let (mut fast_values, mut slow_values) = (Vec::new(), Vec::new());
    for &value in &values {
        let abs = value.to_bits() & 0x7fff_ffff;
        let fast = abs == 0 || (0x3880_0000..0x477f_f000).contains(&abs);
        if fast {
            fast_values.push(value);
        } else {
            slow_values.push(value);
        }
    }
    let check_encode = |w: usize, source: &[f32]| {
        let row_floats = w * 4;
        let rows = source.len().div_ceil(row_floats).max(1);
        let count = rows * row_floats;
        let rgba: Vec<f32> = (0..count)
            .map(|i| source.get(i).copied().unwrap_or(0.0))
            .collect();
        let mut dst = vec![0x1234u16; count];
        encode_f16_flipped(&mut dst, &rgba, w, rows);
        for row in 0..rows {
            for col in 0..row_floats {
                let src = (rows - 1 - row) * row_floats + col;
                let out = row * row_floats + col;
                assert_eq!(
                    dst[out],
                    f32_to_f16(rgba[src]),
                    "w={w} rows={rows} row={row} col={col} bits={:#010x}",
                    rgba[src].to_bits()
                );
            }
        }
    };
    check_encode(16, &fast_values);
    check_encode(7, &fast_values);
    check_encode(16, &slow_values);
    check_encode(7, &values);

    let special = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        0.5,
        2.0f32.powi(-14),
        2.0f32.powi(-15),
        2.0f32.powi(-24),
        2.0f32.powi(-25),
        f32::from_bits(0x007f_ffff),
        f32::from_bits(0x0080_0000),
        65504.0,
        65519.0,
        65520.0,
        65536.0,
        f32::MAX,
        f32::MIN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        -f32::NAN,
        f32::from_bits(0x7fc0_0001),
        f32::from_bits(0xffc0_0001),
        1.0 + 2.0f32.powi(-11),
        1.0 + 3.0 * 2.0f32.powi(-11),
    ];
    let fast = [
        0.0f32,
        -0.0,
        0.25,
        -0.5,
        1.0,
        1.5,
        2.0f32.powi(-14),
        -2.0f32.powi(-14),
        65504.0,
        -65504.0,
        1.0 + 2.0f32.powi(-11),
        1.0 + 3.0 * 2.0f32.powi(-11),
    ];
    let cases: [(usize, usize, &[f32]); 7] = [
        (1, 2, &special),
        (2, 3, &fast),
        (3, 2, &special),
        (5, 3, &special),
        (7, 3, &fast),
        (8, 2, &fast),
        (9, 2, &special),
    ];
    for (w, h, source) in cases {
        let count = w * h * 4;
        let rgba: Vec<f32> = (0..count).map(|i| source[i % source.len()]).collect();
        let mut dst = vec![0x1234u16; count];
        encode_f16_flipped(&mut dst, &rgba, w, h);
        for row in 0..h {
            for col in 0..w * 4 {
                let src = (h - 1 - row) * w * 4 + col;
                let out = row * w * 4 + col;
                assert_eq!(
                    dst[out],
                    f32_to_f16(rgba[src]),
                    "w={w} h={h} row={row} col={col} bits={:#010x}",
                    rgba[src].to_bits()
                );
            }
        }
    }
    let zero_mix = [
        0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, -0.0, -0.0, -0.0, -0.0, 0.0, 0.0, 0.0, 0.0, 0.5,
        0.0, 0.0, 0.0,
    ];
    let (w, h) = (10usize, 3usize);
    let count = w * h * 4;
    let rgba: Vec<f32> = (0..count).map(|i| zero_mix[i % zero_mix.len()]).collect();
    let mut dst = vec![0x5555u16; count];
    encode_f16_flipped(&mut dst, &rgba, w, h);
    for row in 0..h {
        for col in 0..w * 4 {
            let src = (h - 1 - row) * w * 4 + col;
            let out = row * w * 4 + col;
            assert_eq!(
                dst[out],
                f32_to_f16(rgba[src]),
                "zero mix row {row} col {col}"
            );
        }
    }
}

#[test]
pub(super) fn rgba16f_levels_store_half_floats_at_eight_bytes_per_texel() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.allocate_storage_fmt(1, 2048, 1024, TexFormat::Rgba16F)
        .expect("storage");
    assert_eq!(tex.level_bytes(0, 0), 16 * 1024 * 1024);
    assert!(matches!(tex.faces[0][0].data, TexelData::F16(_)));
    let bytes = 16 * 1024 * 1024;
    assert_eq!(
        Texture::estimate_storage_level_bytes(2048, 1024, 1, TexFormat::Rgba16F),
        bytes
    );
    assert_eq!(
        Texture::estimate_stored_bytes(
            2048,
            1024,
            1,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::HalfFloat
        ),
        bytes
    );
    assert_eq!(
        Texture::estimate_stored_bytes(
            2048,
            1024,
            1,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::Float
        ),
        bytes
    );
    assert_eq!(
        Texture::storage_bytes_per_texel(TexFormat::Rgba16F, 0x1908, TexDataType::HalfFloat),
        8
    );
    // Zeroed RGBA32F storage is compact U8 (4 B/texel); real Float uploads stay 16.
    assert_eq!(
        Texture::estimate_storage_level_bytes(2048, 1024, 1, TexFormat::Rgba32F),
        bytes / 2
    );
    assert_eq!(
        Texture::estimate_stored_bytes(
            2048,
            1024,
            1,
            TexFormat::Rgba32F,
            0x1908,
            TexDataType::Float
        ),
        2 * bytes
    );
    assert_eq!(
        Texture::estimate_stored_bytes(
            2048,
            1024,
            1,
            TexFormat::Rgba32F,
            0x1908,
            TexDataType::UnsignedByte
        ),
        bytes / 2
    );
}

#[test]
pub(super) fn rgba16f_uploads_preserve_half_bits_and_encode_general_sources() {
    let pixels = [
        [0x3c00u16, 0xbc00, 0x0001, 0x7bff],
        [0x8000, 0x7c00, 0x3c00, 0x4000],
        [0x0000, 0x0001, 0x7bff, 0xfc00],
    ];
    let bits: Vec<u16> = pixels.iter().flatten().copied().collect();
    let bytes: Vec<u8> = bits.iter().flat_map(|b| b.to_le_bytes()).collect();
    let mut direct = Texture::new(TextureTarget::Tex2D);
    direct
        .upload_2d_src(
            0,
            0,
            3,
            1,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::HalfFloat,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("half upload");
    assert_eq!(direct.level_bytes(0, 0), 3 * 8);
    let TexelData::F16(stored) = &direct.faces[0][0].data else {
        panic!("expected F16 storage");
    };
    assert_eq!(stored.as_slice(), bits.as_slice());

    let mut floats = Vec::new();
    for v in [0.5f32, -2.0, 0.0, 1.5] {
        floats.extend_from_slice(&v.to_le_bytes());
    }
    let mut general = Texture::new(TextureTarget::Tex2D);
    general
        .upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::Float,
            Some(&floats),
            UnpackParams::default(),
        )
        .expect("float upload");
    let TexelData::F16(stored) = &general.faces[0][0].data else {
        panic!("expected F16 storage");
    };
    let want = [0.5f32, -2.0, 0.0, 1.5].map(f32_to_f16);
    assert_eq!(stored.as_slice(), &want);

    let rows = [
        255u8, 0, 0, 128, 0, 255, 0, 255, 0, 0, 255, 64, 255, 255, 255, 255,
    ];
    let unpack = UnpackParams {
        flip_y: true,
        premultiply_alpha: true,
        ..UnpackParams::default()
    };
    let mut transformed = Texture::new(TextureTarget::Tex2D);
    transformed
        .upload_2d_src(
            0,
            0,
            2,
            2,
            TexFormat::Rgba16F,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&rows),
            unpack,
        )
        .expect("transformed upload");
    let TexelData::F16(stored) = &transformed.faces[0][0].data else {
        panic!("expected F16 storage");
    };
    let premul = |px: [u8; 4]| {
        let a = from_u8(px[3]);
        [
            f32_to_f16(from_u8(px[0]) * a),
            f32_to_f16(from_u8(px[1]) * a),
            f32_to_f16(from_u8(px[2]) * a),
            f32_to_f16(a),
        ]
    };
    assert_eq!(&stored[0..4], &premul([0, 0, 255, 64]));
    assert_eq!(&stored[4..8], &premul([255, 255, 255, 255]));
    assert_eq!(&stored[8..12], &premul([255, 0, 0, 128]));
    assert_eq!(&stored[12..16], &premul([0, 255, 0, 255]));

    let mut rgb = Texture::new(TextureTarget::Tex2D);
    rgb.upload_2d_src(
        0,
        0,
        1,
        1,
        TexFormat::Rgba16F,
        0x1907,
        TexDataType::UnsignedByte,
        Some(&[0, 128, 255]),
        UnpackParams::default(),
    )
    .expect("rgb upload");
    let TexelData::F16(stored) = &rgb.faces[0][0].data else {
        panic!("expected F16 storage");
    };
    let want = [
        f32_to_f16(0.0),
        f32_to_f16(from_u8(128)),
        f32_to_f16(1.0),
        f32_to_f16(1.0),
    ];
    assert_eq!(stored.as_slice(), &want);
}

#[test]
pub(super) fn rgba16f_subimage_mipmaps_sample_and_fetch() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.allocate_storage_fmt(1, 2, 2, TexFormat::Rgba16F)
        .expect("storage");
    let reds = [0x0000u16, 0x3c00, 0x4000, 0x4400];
    let mut bytes = Vec::new();
    for r in reds {
        for c in [r, 0, 0, 0x3c00] {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    tex.sub_image_2d_src(
        0,
        0,
        0,
        0,
        2,
        2,
        0x1908,
        TexDataType::HalfFloat,
        &bytes,
        UnpackParams::default(),
    )
    .expect("sub upload");
    assert_eq!(tex.level_bytes(0, 0), 2 * 2 * 8);
    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert_eq!(sample_2d_at(&tex, &linear, 0.5, 0.5), [1.75, 0.0, 0.0, 1.0]);
    let fetch = tex.texel_fetch_2d(Lane4::splat_i32(1), Lane4::splat_i32(0), Lane4::zero());
    assert_eq!(lane0(fetch), [1.0, 0.0, 0.0, 1.0]);

    let mut mips = Texture::new(TextureTarget::Tex2D);
    let mut bytes = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let red = match (x % 2, y % 2) {
                (0, 0) => 0.0,
                (1, 0) => 1.0,
                (0, 1) => 2.0,
                _ => 4.0,
            };
            for c in [red, 0.0, 0.0, 1.0] {
                bytes.extend_from_slice(&f32_to_f16(c).to_le_bytes());
            }
        }
    }
    mips.upload_2d_src(
        0,
        0,
        4,
        4,
        TexFormat::Rgba16F,
        0x1908,
        TexDataType::HalfFloat,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("mip upload");
    mips.generate_mipmaps();
    assert_eq!(mips.mip_count(), 3);
    assert_eq!(mips.level_bytes(0, 0), 16 * 8);
    assert_eq!(mips.level_bytes(0, 1), 4 * 8);
    assert_eq!(mips.level_bytes(0, 2), 8);
    assert!(matches!(mips.faces[0][1].data, TexelData::F16(_)));
    assert!(matches!(mips.faces[0][2].data, TexelData::F16(_)));
    assert_eq!(
        read_level_texel(&mips.faces[0][1], 0),
        [1.75, 0.0, 0.0, 1.0]
    );
    assert_eq!(
        read_level_texel(&mips.faces[0][2], 0),
        [1.75, 0.0, 0.0, 1.0]
    );
}

#[test]
pub(super) fn upload_unsigned_short_565() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        1,
        1,
        TexFormat::Rgb8,
        TexDataType::UnsignedShort565,
        Some(&[0x00, 0xF8]),
        UnpackParams::default(),
    )
    .expect("565");
    assert_eq!(
        tex.copy_rgba8(0, 0).expect("level 0").2,
        vec![255, 0, 0, 255]
    );
}

#[test]
pub(super) fn upload_alignment_stride() {
    let padded: [u8; 24] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0, 10, 11, 12, 13, 14, 15, 16, 17, 18, 0, 0, 0,
    ];
    let mut wide = Texture::new(TextureTarget::Tex2D);
    wide.upload_2d(
        0,
        0,
        3,
        2,
        TexFormat::Rgb8,
        TexDataType::UnsignedByte,
        Some(&padded),
        UnpackParams {
            alignment: 4,
            ..UnpackParams::default()
        },
    )
    .expect("aligned");

    let tight: [u8; 18] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
    ];
    let mut packed = Texture::new(TextureTarget::Tex2D);
    packed
        .upload_2d(
            0,
            0,
            3,
            2,
            TexFormat::Rgb8,
            TexDataType::UnsignedByte,
            Some(&tight),
            UnpackParams {
                alignment: 1,
                ..UnpackParams::default()
            },
        )
        .expect("packed");

    let (_, _, a) = wide.copy_rgba8(0, 0).expect("level 0");
    let (_, _, b) = packed.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(a, b);
    assert_eq!(&a[12..16], &[10, 11, 12, 255]);
}

#[test]
pub(super) fn upload_flip_y_and_premultiply() {
    let rows: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&rows),
        UnpackParams {
            flip_y: true,
            ..UnpackParams::default()
        },
    )
    .expect("flip");
    let (_, _, flipped) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(&flipped[0..4], &[0, 0, 255, 255]);
    assert_eq!(&flipped[4..8], &[255, 255, 0, 255]);
    assert_eq!(&flipped[12..16], &[0, 255, 0, 255]);

    let mut pre = Texture::new(TextureTarget::Tex2D);
    pre.upload_2d(
        0,
        0,
        1,
        1,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[128, 64, 32, 128]),
        UnpackParams {
            premultiply_alpha: true,
            ..UnpackParams::default()
        },
    )
    .expect("premultiply");
    let (_, _, premul) = pre.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(premul, vec![64, 32, 16, 128]);
}

#[test]
pub(super) fn upload_truncated_buffer_pads_zero() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        4,
        4,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[1, 2, 3, 4]),
        UnpackParams::default(),
    )
    .expect("truncated");
    let (w, h, data) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!((w, h), (4, 4));
    assert_eq!(data.len(), 64);
    assert_eq!(&data[0..4], &[1, 2, 3, 4]);
    assert!(data[4..].iter().all(|b| *b == 0));
}

#[test]
pub(super) fn sub_image_partial_update() {
    let mut tex = upload_rgba8(4, 4, &[0u8; 64]);
    let red = [255u8, 0, 0, 255];
    let patch = [red, red, red, red].concat();
    tex.sub_image_2d(
        0,
        0,
        1,
        1,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        &patch,
        UnpackParams::default(),
    )
    .expect("sub image");
    let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(&data[20..24], &red);
    assert_eq!(&data[24..28], &red);
    assert_eq!(&data[0..4], &[0, 0, 0, 0]);
    assert_eq!(&data[60..64], &[0, 0, 0, 0]);
}

pub(super) fn solid_level(
    tex: &mut Texture,
    level: usize,
    width: u32,
    height: u32,
    color: [u8; 4],
) {
    let bytes = color.repeat((width * height) as usize);
    tex.upload_2d(
        0,
        level,
        width,
        height,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("level upload");
}

#[test]
pub(super) fn generate_mipmaps_box_filter() {
    let mut texels = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let white = (x + y) % 2 == 0;
            texels.extend_from_slice(if white {
                &[255, 255, 255, 255]
            } else {
                &[0, 0, 0, 255]
            });
        }
    }
    let mut tex = upload_rgba8(4, 4, &texels);
    tex.generate_mipmaps();
    assert_eq!(tex.mip_count(), 3);
    assert_eq!(tex.size_at_lod(1), (2.0, 2.0));
    assert_eq!(tex.size_at_lod(2), (1.0, 1.0));
    assert_eq!(
        tex.copy_rgba8(0, 2).expect("mip 2").2,
        vec![128, 128, 128, 255]
    );
    assert_eq!(
        tex.copy_rgba8(0, 1).expect("mip 1").2,
        [128u8, 128, 128, 255].repeat(4)
    );
}

#[test]
pub(super) fn level_dims_reports_the_stored_face_level() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    tex.upload_2d(
        2,
        1,
        3,
        5,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        None,
        UnpackParams::default(),
    )
    .expect("face upload");
    assert_eq!(tex.level_dims(2, 1), Some((3, 5)));
    assert_eq!(tex.level_dims(3, 1), None);
    assert_eq!(Texture::new(TextureTarget::Tex2D).level_dims(0, 0), None);
}

#[test]
pub(super) fn quad_lod_selects_mip_levels() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
    solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
    solid_level(&mut tex, 2, 1, 1, [0, 0, 255, 255]);
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };

    // One-texel UV derivative: rho = 1, LOD = 0, so mip 0.
    let u = Lane4::from_f32s(0.125, 0.375, 0.125, 0.375);
    let v = Lane4::from_f32s(0.125, 0.125, 0.375, 0.375);
    let out = tex.sample_2d(&state, u, v);
    assert_texel(
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ],
        [255, 0, 0, 255],
    );

    // Four-texel UV derivative: rho = 16, LOD = 2, so mip 2.
    let u4 = Lane4::from_f32s(0.125, 1.125, 0.125, 1.125);
    let out = tex.sample_2d(&state, u4, v);
    assert_texel(
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ],
        [0, 0, 255, 255],
    );
}

#[test]
pub(super) fn trilinear_blends_adjacent_levels() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
    solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let out = tex.sample_2d_lod(
        &state,
        Lane4::splat_f32(0.5),
        Lane4::splat_f32(0.5),
        Lane4::splat_f32(0.5),
    );
    let r = out[0].to_f32s()[0];
    let g = out[1].to_f32s()[0];
    assert!((r - 0.5).abs() < 1e-3, "r = {r}");
    assert!((g - 0.5).abs() < 1e-3, "g = {g}");
}

#[test]
pub(super) fn sample_cube_all_faces() {
    let colors: [[u8; 4]; 6] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 255, 255, 255],
    ];
    let dirs: [(f32, f32, f32); 6] = [
        (1.0, 0.0, 0.0),
        (-1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0),
        (0.0, -1.0, 0.0),
        (0.0, 0.0, 1.0),
        (0.0, 0.0, -1.0),
    ];
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for (face, color) in colors.iter().enumerate() {
        tex.upload_2d(
            face,
            0,
            1,
            1,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(color),
            UnpackParams::default(),
        )
        .expect("cube face");
    }
    assert_eq!(tex.mip_count(), 1);
    let state = SamplerState::default();
    for (face, (x, y, z)) in dirs.iter().enumerate() {
        let out = tex.sample_cube(
            &state,
            Lane4::splat_f32(*x),
            Lane4::splat_f32(*y),
            Lane4::splat_f32(*z),
        );
        let actual = [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ];
        assert_texel(actual, colors[face]);
    }
}

#[test]
pub(super) fn bound_samplers_unbound_is_opaque_black() {
    let mut units = BoundSamplers::new();
    let black = units.sample_2d(0, Lane4::zero(), Lane4::zero());
    assert_eq!(black[0].to_f32s(), [0.0; 4]);
    assert_eq!(black[3].to_f32s(), [1.0; 4]);
    assert_eq!(units.texture_size_2d(0, 0), (1.0, 1.0));

    let tex = upload_rgba8(1, 1, &[255, 0, 0, 255]);
    assert!(units.bind(0, &tex, SamplerState::default()));
    assert!(!units.bind(MAX_SAMPLERS as u8, &tex, SamplerState::default()));
    let out = units.sample_2d(0, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
    assert_texel(
        [
            out[0].to_f32s()[0],
            out[1].to_f32s()[0],
            out[2].to_f32s()[0],
            out[3].to_f32s()[0],
        ],
        [255, 0, 0, 255],
    );
    assert_eq!(units.texture_size_2d(0, 0), (1.0, 1.0));
}

/// Builds a `width x height` RGBA8 texture with `r = x * 64` in every row.
pub(super) fn column_ramp(width: u32, height: u32) -> Texture {
    let mut bytes = Vec::new();
    for _ in 0..height {
        for x in 0..width {
            bytes.extend_from_slice(&[(x * 64) as u8, 0, 0, 255]);
        }
    }
    upload_rgba8(width, height, &bytes)
}

/// Samples `sample_2d` with the same `u`/`v` in every lane and returns lane 0.
pub(super) fn sample_2d_at(tex: &Texture, state: &SamplerState, u: f32, v: f32) -> [f32; 4] {
    let out = tex.sample_2d(state, Lane4::splat_f32(u), Lane4::splat_f32(v));
    [
        out[0].to_f32s()[0],
        out[1].to_f32s()[0],
        out[2].to_f32s()[0],
        out[3].to_f32s()[0],
    ]
}

/// Samples `sample_2d` for a full 2x2 quad, returning one color per lane.
pub(super) fn quad_sample(
    tex: &Texture,
    state: &SamplerState,
    us: [f32; 4],
    vs: [f32; 4],
) -> [[f32; 4]; 4] {
    let out = tex.sample_2d(
        state,
        Lane4::from_f32s(us[0], us[1], us[2], us[3]),
        Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]),
    );
    let c0 = out[0].to_f32s();
    let c1 = out[1].to_f32s();
    let c2 = out[2].to_f32s();
    let c3 = out[3].to_f32s();
    core::array::from_fn(|lane| [c0[lane], c1[lane], c2[lane], c3[lane]])
}

/// Same texels as a U8 level and as an F32 level, for fast-path diffing.
pub(super) fn paired_levels(width: u32, height: u32) -> (MipLevel, MipLevel) {
    let mut bytes = Vec::new();
    let mut floats = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let texel = [
                ((x * 37 + y * 11) % 256) as u8,
                ((x * 5 + y * 91) % 256) as u8,
                ((x * 173 + y * 29) % 256) as u8,
                ((x * 61 + y * 7) % 256) as u8,
            ];
            bytes.extend_from_slice(&texel);
            floats.extend(texel.iter().map(|b| from_u8(*b)));
        }
    }
    (
        MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new(bytes)),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
        MipLevel {
            width,
            height,
            depth: 1,
            format: TexFormat::Rgba32F,
            data: TexelData::F32(Rc::new(floats)),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        },
    )
}

#[test]
pub(super) fn quad_lod_matches_lane_derivatives() {
    let quads = [
        ([0.125, 0.375, 0.125, 0.375], [0.125, 0.125, 0.375, 0.375]),
        ([0.0, 0.5, 0.25, 1.0], [0.75, 0.25, 0.0, 0.5]),
        ([1.5, -0.25, 0.0, 2.0], [-1.0, 0.5, 3.0, 0.125]),
    ];
    let (w, h) = (7u32, 5u32);
    let sx = Lane4::splat_f32(w as f32);
    let sy = Lane4::splat_f32(h as f32);
    for (us, vs) in quads {
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let dux = u.dfdx().mul(sx);
        let duy = u.dfdy().mul(sx);
        let dvx = v.dfdx().mul(sy);
        let dvy = v.dfdy().mul(sy);
        let rho_x = dux.mul(dux).add(dvx.mul(dvx));
        let rho_y = duy.mul(duy).add(dvy.mul(dvy));
        let expected = rho_x.max(rho_y).log2().mul(Lane4::splat_f32(0.5));
        assert_eq!(quad_lod(u, v, w, h).to_bits(), expected.to_bits());
    }
}

/// `implicit_lod` pays one inline `log2` of `rho_sq` and no `sqrt`, and its LOD stays inside
/// `1e-4` of `f32::log2` (measured 1.9e-6, one ULP at magnitude 16) across `rho_sq` in
/// `[1e-6, 1e6]`; zero, NaN and infinite coordinates all resolve to a finite level.
#[test]
pub(super) fn implicit_lod_stays_within_a_mip_level_of_log2() {
    let state = SamplerState::default();
    let quad = |s: f32| {
        (
            Lane4::from_f32s(0.0, s, 0.0, s),
            Lane4::from_f32s(0.0, 0.0, s, s),
        )
    };
    // One-texel axes make `rho_sq` the squared spacing, so the LOD is exactly `log2(s)`.
    let mut worst = 0.0f32;
    let mut s = 1e-3f32;
    while s <= 1e3 {
        let (u, v) = quad(s);
        let lod = state.implicit_lod(u, v, 1, 1);
        worst = worst.max((lod - s.log2()).abs());
        s *= 1.000_976_6;
    }
    assert!(worst < 1e-4, "max implicit LOD error {worst}");

    // A constant coordinate has no derivative, so `rho_sq` is zero and the inline log2 clamps
    // to its `MIN_POSITIVE` answer instead of returning `-inf`.
    let flat = Lane4::splat_f32(0.5);
    assert_eq!(state.implicit_lod(flat, flat, 8, 8), -63.0);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let u = Lane4::from_f32s(0.0, bad, 0.0, bad);
        let lod = state.implicit_lod(u, u, 8, 8);
        assert!(lod.is_finite(), "{bad} produced {lod}");
    }
    let inf = Lane4::from_f32s(0.0, f32::INFINITY, 0.0, f32::INFINITY);
    assert_eq!(state.implicit_lod(inf, inf, 8, 8), 64.0);
}

/// The inline log2 must match `f32::log2` closely and be exact at powers of two.
#[test]
pub(super) fn fast_log2_f32_matches_std_log2() {
    assert_eq!(fast_log2_f32(1.0), 0.0);
    assert_eq!(fast_log2_f32(2.0), 1.0);
    assert_eq!(fast_log2_f32(4.0), 2.0);
    assert_eq!(fast_log2_f32(1024.0), 10.0);
    // Zero, negatives and denormals clamp to `MIN_POSITIVE`; unlike `Lane4::log2`,
    // which returns `-inf` or NaN, this scalar helper only serves a finite rho.
    assert_eq!(fast_log2_f32(0.0), -126.0);
    assert_eq!(fast_log2_f32(-1.0), -126.0);
    assert_eq!(fast_log2_f32(1e-40), -126.0);
    for e in -126..=127 {
        assert_eq!(fast_log2_f32(2f32.powi(e)), e as f32, "2^{e}");
    }
    let mut worst = 0.0f32;
    let mut x = 1e-6f32;
    while x <= 1e6 {
        worst = worst.max((fast_log2_f32(x) - x.log2()).abs());
        x *= 1.000_976_6;
    }
    assert!(worst < 0.002, "max log2 error {worst}");
}

#[test]
pub(super) fn u8_fast_path_matches_reference_sampling() {
    let coords = [
        -1.5f32, -0.25, 0.0, 0.0625, 0.25, 0.5, 0.75, 0.999, 1.0, 1.25, 2.0, 3.5,
    ];
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(4u32, 4u32), (3, 5)] {
        let (fast, reference) = paired_levels(w, h);
        let TexelData::U8(bytes) = &fast.data else {
            unreachable!("u8 level")
        };
        for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    for &s in &coords {
                        for &t in &coords {
                            let got = sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                            let want = sample_level(&reference, s, t, filter, wrap_s, wrap_t);
                            for ch in 0..4 {
                                assert!(
                                    (got[ch] - want[ch]).abs() < 1e-6,
                                    "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} ({s}, {t}) \
                                         channel {ch}: {} vs {}",
                                    got[ch],
                                    want[ch]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Four lanes sampled in one call must equal four single-lane fast-path calls.
#[test]
pub(super) fn quad_u8_sampling_matches_per_lane_reference() {
    let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
    let us = [coords[0], coords[3], coords[6], coords[8]];
    let vs = [coords[1], coords[4], coords[7], coords[9]];
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(4u32, 4u32), (3, 5)] {
        let (level, _) = paired_levels(w, h);
        let TexelData::U8(bytes) = &level.data else {
            unreachable!("u8 level")
        };
        for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    let quad = sample_level_quad(&level, us, vs, filter, wrap_s, wrap_t);
                    for lane in 0..4 {
                        let want = sample_level_u8(
                            bytes, w, h, us[lane], vs[lane], filter, wrap_s, wrap_t,
                        );
                        for ch in 0..4 {
                            let got = quad[ch].to_f32s()[lane];
                            let tol = if filter == FilterMode::Linear {
                                FIXED_STEP
                            } else {
                                0.0
                            };
                            assert_close(
                                got,
                                want[ch],
                                tol,
                                &format!(
                                    "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} lane {lane} \
                                         channel {ch}"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Replays `bilerp_rgba8_lane` in plain integer arithmetic and compares it with the f32
/// bilinear reference: at most one 8-bit step, and exact at both endpoints.
#[test]
pub(super) fn fixed_point_bilerp_matches_f32_within_one_step() {
    /// The integer formula, in `0.0..=1.0` units.
    fn replay(
        t00: [u8; 4],
        t10: [u8; 4],
        t01: [u8; 4],
        t11: [u8; 4],
        fx: f32,
        fy: f32,
    ) -> [f32; 4] {
        let (wx1, wy1) = (fixed_weight(fx) as u32, fixed_weight(fy) as u32);
        let (wx0, wy0) = (256 - wx1, 256 - wy1);
        core::array::from_fn(|c| {
            let top = t00[c] as u32 * wx0 + t10[c] as u32 * wx1;
            let bot = t01[c] as u32 * wx0 + t11[c] as u32 * wx1;
            (top * wy0 + bot * wy1) as f32 * INV_255_65536
        })
    }

    /// The f32 reference: two lerps in texel units, one scale at the end.
    fn reference(
        t00: [u8; 4],
        t10: [u8; 4],
        t01: [u8; 4],
        t11: [u8; 4],
        fx: f32,
        fy: f32,
    ) -> [f32; 4] {
        core::array::from_fn(|c| {
            let (a, b) = (t00[c] as f32, t10[c] as f32);
            let (d, e) = (t01[c] as f32, t11[c] as f32);
            let top = a + (b - a) * fx;
            let bot = d + (e - d) * fx;
            (top + (bot - top) * fy) * INV_255
        })
    }

    fn check(t: [[u8; 4]; 4], fx: f32, fy: f32) {
        let want = reference(t[0], t[1], t[2], t[3], fx, fy);
        let got = replay(t[0], t[1], t[2], t[3], fx, fy);
        // The production kernel must reproduce the integer replay bit for bit.
        let kernel = bilerp_rgba8_lane(
            u32::from_le_bytes(t[0]),
            u32::from_le_bytes(t[1]),
            u32::from_le_bytes(t[2]),
            u32::from_le_bytes(t[3]),
            fixed_weight(fx),
            fixed_weight(fy),
        )
        .mul(Lane4::splat_f32(INV_255_65536))
        .to_f32s();
        for c in 0..4 {
            let case = format!("{t:?} ({fx}, {fy}) channel {c}");
            assert_eq!(
                kernel[c].to_bits(),
                got[c].to_bits(),
                "{case}: kernel vs replay"
            );
            assert_close(got[c], want[c], FIXED_STEP, &case);
        }
    }

    let quads = [
        [
            [0, 0, 0, 255],
            [255, 0, 0, 255],
            [0, 255, 0, 128],
            [255, 255, 255, 0],
        ],
        [[0; 4], [255; 4], [255; 4], [0; 4]],
        [[255; 4]; 4],
        [[0; 4]; 4],
    ];
    for fx in [0.0f32, 0.5, 0.999] {
        for fy in [0.0f32, 0.5, 0.999] {
            for t in quads {
                check(t, fx, fy);
            }
        }
    }

    // `fx = 0` selects the left column, `fy = 1` the bottom row, matching f32 exactly.
    let q = [
        [10u8, 20, 30, 40],
        [50, 60, 70, 80],
        [90, 100, 110, 120],
        [130, 140, 150, 160],
    ];
    for (fx, fy, want) in [
        (0.0f32, 0.0f32, q[0]),
        (0.0, 1.0, q[2]),
        (1.0, 0.0, q[1]),
        (1.0, 1.0, q[3]),
    ] {
        let got = replay(q[0], q[1], q[2], q[3], fx, fy);
        for c in 0..4 {
            assert_eq!(
                got[c].to_bits(),
                (want[c] as f32 * INV_255).to_bits(),
                "({fx}, {fy}) channel {c}"
            );
        }
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    for _ in 0..1000 {
        let texel = |v: u64| {
            [
                (v >> 8) as u8,
                (v >> 24) as u8,
                (v >> 40) as u8,
                (v >> 56) as u8,
            ]
        };
        let t = core::array::from_fn(|_| texel(xorshift(&mut seed)));
        let fx = (xorshift(&mut seed) >> 40) as f32 / 16_777_216.0;
        let fy = (xorshift(&mut seed) >> 40) as f32 / 16_777_216.0;
        check(t, fx, fy);
    }

    // Negative control: the horizontal weight must be the one `fx` selects, so swapping
    // it has to leave the bound by a wide margin.
    let ramp = [[0u8; 4], [255; 4], [0; 4], [255; 4]];
    let (fx, fy) = (0.25f32, 0.0f32);
    let want = reference(ramp[0], ramp[1], ramp[2], ramp[3], fx, fy);
    let swapped = replay(ramp[0], ramp[1], ramp[2], ramp[3], 1.0 - fx, fy);
    assert!(
        (swapped[0] - want[0]).abs() > FIXED_STEP,
        "negative control: swapped weight stayed within {FIXED_STEP}"
    );
}

/// The 2-pixel quad kernel must reproduce the scalar lane kernel bit for bit.
#[test]
pub(super) fn bilerp_rgba8_quad_matches_lane_bit_for_bit() {
    fn check(p: [[u32; 4]; 4], wx: [i32; 4], wy: [i32; 4]) {
        let (p00, p10, p01, p11) = (p[0], p[1], p[2], p[3]);
        let got = bilerp_rgba8_quad(
            p00,
            p10,
            p01,
            p11,
            weight4(wx[0], wx[1], wx[2], wx[3]),
            weight4(wy[0], wy[1], wy[2], wy[3]),
        );
        for l in 0..4 {
            let want =
                bilerp_rgba8_lane(p00[l], p10[l], p01[l], p11[l], wx[l] as i16, wy[l] as i16)
                    .to_f32s();
            for c in 0..4 {
                let got = got[c].to_f32s()[l];
                assert_eq!(
                    got.to_bits(),
                    want[c].to_bits(),
                    "{p:?} wx {wx:?} wy {wy:?} lane {l} channel {c}: {got} vs {}",
                    want[c]
                );
            }
        }
    }

    let texel_sets: [[[u32; 4]; 4]; 4] = [
        [[0; 4]; 4],
        [[u32::MAX; 4]; 4],
        [
            [0x8040_2010, 0x0102_0304, 0xFEDC_BA98, 0x7F80_00FF],
            [0x0000_00FF, 0xFF00_0000, 0x00FF_00FF, 0xFF00_FF00],
            [0x1234_5678, 0x9ABC_DEF0, 0x0F0F_0F0F, 0xF0F0_F0F0],
            [0xDEAD_BEEF, 0xCAFE_BABE, 0x1357_9BDF, 0x2468_ACE0],
        ],
        [
            [0x0000_00FF, 0xFF00_0000, 0x00FF_00FF, 0xFF00_FF00],
            [0xFF; 4],
            [0x8040_2010, 0x0102_0304, 0xFEDC_BA98, 0x7F80_00FF],
            [0x1111_1111, 0x2222_2222, 0x4444_4444, 0x8888_8888],
        ],
    ];
    let weights = [
        [0, 0, 0, 0],
        [128, 128, 128, 128],
        [255, 255, 255, 255],
        [256, 256, 256, 256],
        [0, 128, 255, 256],
    ];
    for p in texel_sets {
        for wx in weights {
            for wy in weights {
                check(p, wx, wy);
            }
        }
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for _ in 0..1000 {
        let p = core::array::from_fn(|_| core::array::from_fn(|_| xorshift(&mut seed) as u32));
        let wx = core::array::from_fn(|_| (xorshift(&mut seed) % 257) as i32);
        let wy = core::array::from_fn(|_| (xorshift(&mut seed) % 257) as i32);
        check(p, wx, wy);
    }

    // Negative control: a horizontal weight swap must move an asymmetric blend.
    let p = [[0u32; 4], [u32::MAX; 4], [0; 4], [u32::MAX; 4]];
    let left = bilerp_rgba8_quad(
        p[0],
        p[1],
        p[2],
        p[3],
        weight4(64, 64, 64, 64),
        weight4(0, 0, 0, 0),
    );
    let right = bilerp_rgba8_quad(
        p[0],
        p[1],
        p[2],
        p[3],
        weight4(192, 192, 192, 192),
        weight4(0, 0, 0, 0),
    );
    assert_ne!(
        left[0].to_f32s()[0].to_bits(),
        right[0].to_f32s()[0].to_bits()
    );
}

/// The inline trunc form must match `f32::round` for every non-negative LOD.
#[test]
pub(super) fn nearest_level_matches_f32_round() {
    let max = 3;
    let values = [
        0.0f32, 0.25, 0.49999997, 0.5, 0.50000006, 0.75, 1.0, 1.4999999, 1.5, 2.5, 2.9999998, 3.0,
        3.5, 10.0, 1e9,
    ];
    for l in values {
        let want = (l.min(max as f32).round() as usize).min(max);
        assert_eq!(nearest_level(l, max), want, "lod {l}");
        let (lo, hi, frac) = mip_levels(l, MipFilterMode::Nearest, max);
        assert_eq!((lo, hi, frac), (want, want, 0.0), "mip {l}");
    }
    // `lod <= 0` and non-finite LODs select level 0 without rounding.
    for l in [
        0.0f32,
        -0.0,
        -1.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ] {
        assert_eq!(nearest_level(l, max), 0, "lod {l}");
    }
}

/// Pushes one textured `Rgba32F` level, so comparisons need no U8 normalization slack.
pub(super) fn push_float_level(tex: &mut Texture, width: u32, height: u32) {
    let mut floats = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let rgba = [
                (x as f32) * 0.0625,
                (y as f32) * 0.0625,
                ((x + y) % 4) as f32 * 0.25,
                1.0,
            ];
            floats.extend(rgba);
        }
    }
    tex.faces[0].push(MipLevel {
        width,
        height,
        depth: 1,
        format: TexFormat::Rgba32F,
        data: TexelData::F32(Rc::new(floats)),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
}

/// Pushes one textured `Rgba16F` level, encoded through `f32_to_f16`.
pub(super) fn push_f16_level(tex: &mut Texture, width: u32, height: u32) {
    let mut halves = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let rgba = [
                (x as f32) * 0.0625 - 0.5,
                (y as f32) * 0.0625,
                ((x + y) % 4) as f32 * 0.25,
                if (x + y) % 3 == 0 { 0.0 } else { 1.0 },
            ];
            halves.extend(rgba.map(f32_to_f16));
        }
    }
    tex.faces[0].push(MipLevel {
        width,
        height,
        depth: 1,
        format: TexFormat::Rgba16F,
        data: TexelData::F16(Rc::new(halves)),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
}

/// Near-uniform LODs must take the whole-quad path and still match `sample_face_lod`.
#[test]
pub(super) fn sample_2d_lod_near_uniform_matches_per_lane_reference() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut tex, 8, 8);
    push_float_level(&mut tex, 4, 4);
    push_float_level(&mut tex, 2, 2);
    // Barycentric rounding moves the lanes by one ULP, never by a whole mip level.
    let lods = [0.4999999f32, 0.5, 0.5000001, 0.5];
    let lod = Lane4::from_f32s(lods[0], lods[1], lods[2], lods[3]);
    let us = [0.13, 0.37, 0.61, 0.89];
    let vs = [0.21, 0.43, 0.67, 0.93];
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    let states = [
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::MirroredRepeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
    ];
    for state in states {
        let quad = tex.sample_2d_lod(&state, u, v, lod);
        for lane in 0..4 {
            let want = tex.sample_face_lod(0, us[lane], vs[lane], lods[lane], &state);
            for ch in 0..4 {
                let got = quad[ch].to_f32s()[lane];
                assert_eq!(
                    got.to_bits(),
                    want[ch].to_bits(),
                    "{state:?} lane {lane} channel {ch}: {got} vs {}",
                    want[ch]
                );
            }
        }
    }
    // Lanes that floor to different levels must still match the per-lane fallback.
    let split = [0.9999f32, 1.0001, 0.9999, 1.0001];
    let split_lod = Lane4::from_f32s(split[0], split[1], split[2], split[3]);
    for state in states {
        let quad = tex.sample_2d_lod(&state, u, v, split_lod);
        for lane in 0..4 {
            let want = tex.sample_face_lod(0, us[lane], vs[lane], split[lane], &state);
            for ch in 0..4 {
                let got = quad[ch].to_f32s()[lane];
                assert_eq!(
                    got.to_bits(),
                    want[ch].to_bits(),
                    "split {state:?} lane {lane} channel {ch}: {got} vs {}",
                    want[ch]
                );
            }
        }
    }
}

/// The U8 quad path keeps the same LOD choice; only normalization rounding may differ.
#[test]
pub(super) fn sample_2d_lod_near_uniform_matches_u8_reference() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    for level in 0..3u32 {
        let size = 8u32 >> level;
        let TexelData::U8(bytes) = paired_levels(size, size).0.data else {
            unreachable!("paired_levels returns u8")
        };
        tex.upload_2d(
            0,
            level as usize,
            size,
            size,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("u8 level");
    }
    let lods = [0.4999999f32, 0.5, 0.5000001, 0.5];
    let lod = Lane4::from_f32s(lods[0], lods[1], lods[2], lods[3]);
    let us = [0.13, 0.37, 0.61, 0.89];
    let vs = [0.21, 0.43, 0.67, 0.93];
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let quad = tex.sample_2d_lod(&state, u, v, lod);
    for lane in 0..4 {
        let want = tex.sample_face_lod(0, us[lane], vs[lane], lods[lane], &state);
        for ch in 0..4 {
            let got = quad[ch].to_f32s()[lane];
            assert_close(
                got,
                want[ch],
                FIXED_STEP,
                &format!("lane {lane} channel {ch}"),
            );
        }
    }
}

#[test]
pub(super) fn sample_2d_without_mip_filter_samples_level_zero() {
    let tex = column_ramp(4, 4);
    let nearest = nearest_state(WrapMode::ClampToEdge);
    let us = [0.125, 0.375, 0.125, 0.375];
    let vs = [0.125, 0.125, 0.375, 0.375];
    let got = quad_sample(&tex, &nearest, us, vs);
    assert_texel(got[0], [0, 0, 0, 255]);
    assert_texel(got[1], [64, 0, 0, 255]);
    assert_texel(got[2], [0, 0, 0, 255]);
    assert_texel(got[3], [64, 0, 0, 255]);

    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..nearest
    };
    // u = 0.3125 lands at x = 0.75, so bilinear taps texels 0 and 1 at 0.75.
    for lane in quad_sample(&tex, &linear, [0.3125; 4], [0.5; 4]) {
        assert_eq!(red_u8(lane), 48);
        assert_eq!(lane[3], 1.0);
    }
}

#[test]
pub(super) fn sample_2d_mixed_filters_select_by_rho() {
    let tex = column_ramp(4, 4);
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::None,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    // Only lane 0 has a zero gradient; the rest magnify past one texel per pixel.
    let us = [0.3125, 0.3125, 0.3125, 0.8125];
    let got = quad_sample(&tex, &state, us, [0.5; 4]);
    assert_eq!(red_u8(got[0]), 48);
    assert_eq!(red_u8(got[1]), 64);
    assert_eq!(red_u8(got[2]), 64);
    assert_eq!(red_u8(got[3]), 192);
}

#[test]
pub(super) fn sample_2d_trilinear_blends_adjacent_levels() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    solid_level(&mut tex, 0, 4, 4, [255, 0, 0, 255]);
    solid_level(&mut tex, 1, 2, 2, [0, 255, 0, 255]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    // A sqrt(2)-texel quad step gives rho = 2, so the derived LOD is 0.5.
    let step = core::f32::consts::SQRT_2 / 4.0;
    let us = [0.125, 0.125 + step, 0.125, 0.125 + step];
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::splat_f32(0.125);
    let derived = tex.sample_2d(&state, u, v);
    let explicit = tex.sample_2d_lod(&state, u, v, Lane4::splat_f32(0.5));
    for channel in 0..4 {
        for lane in 0..4 {
            let (a, b) = (
                derived[channel].to_f32s()[lane],
                explicit[channel].to_f32s()[lane],
            );
            assert!(
                (a - b).abs() < 1e-3,
                "channel {channel} lane {lane}: {a} vs {b}"
            );
        }
    }
    for lane in quad_sample(&tex, &state, us, [0.125; 4]) {
        assert!((lane[0] - 0.5).abs() < 1e-3, "r = {}", lane[0]);
        assert!((lane[1] - 0.5).abs() < 1e-3, "g = {}", lane[1]);
        assert_eq!(lane[3], 1.0);
    }
}

#[test]
pub(super) fn sample_2d_wrap_modes_pot_and_npot() {
    let nearest = |wrap_s| SamplerState {
        min_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::None,
        mag_filter: FilterMode::Nearest,
        wrap_s,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let linear = |wrap_s| SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..nearest(wrap_s)
    };
    let pot = column_ramp(4, 4);
    assert_eq!(
        red_u8(sample_2d_at(&pot, &nearest(WrapMode::Repeat), 1.25, 0.5)),
        64
    );
    assert_eq!(
        red_u8(sample_2d_at(&pot, &nearest(WrapMode::Repeat), -0.25, 0.5)),
        192
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &nearest(WrapMode::ClampToEdge),
            1.25,
            0.5
        )),
        192
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &nearest(WrapMode::ClampToEdge),
            -0.25,
            0.5
        )),
        0
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &nearest(WrapMode::MirroredRepeat),
            1.25,
            0.5
        )),
        128
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &nearest(WrapMode::MirroredRepeat),
            -0.25,
            0.5
        )),
        0
    );
    assert_eq!(
        red_u8(sample_2d_at(&pot, &linear(WrapMode::Repeat), 1.25, 0.5)),
        32
    );
    assert_eq!(
        red_u8(sample_2d_at(&pot, &linear(WrapMode::Repeat), -0.25, 0.5)),
        160
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &linear(WrapMode::MirroredRepeat),
            -0.25,
            0.5
        )),
        32
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &pot,
            &linear(WrapMode::ClampToEdge),
            -0.25,
            0.5
        )),
        0
    );

    let npot = column_ramp(3, 3);
    assert_eq!(
        red_u8(sample_2d_at(&npot, &nearest(WrapMode::Repeat), 1.5, 0.5)),
        64
    );
    assert_eq!(
        red_u8(sample_2d_at(&npot, &nearest(WrapMode::Repeat), -0.25, 0.5)),
        128
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &npot,
            &nearest(WrapMode::ClampToEdge),
            1.5,
            0.5
        )),
        128
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &npot,
            &nearest(WrapMode::MirroredRepeat),
            1.5,
            0.5
        )),
        64
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &npot,
            &nearest(WrapMode::MirroredRepeat),
            -0.25,
            0.5
        )),
        0
    );
    assert_eq!(
        red_u8(sample_2d_at(&npot, &linear(WrapMode::Repeat), 1.5, 0.5)),
        64
    );
    assert_eq!(
        red_u8(sample_2d_at(
            &npot,
            &linear(WrapMode::MirroredRepeat),
            -0.25,
            0.5
        )),
        16
    );
}
