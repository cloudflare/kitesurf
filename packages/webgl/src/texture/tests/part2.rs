// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// NEAREST takes `floor(frac(u) * w)` (ES 3.0 §3.8.10.1), so REPEAT never shifts a texel.
#[test]
pub(super) fn nearest_repeat_samples_the_texel_containing_the_coordinate() {
    let red = [255u8, 0, 0, 255];
    let blue = [0u8, 0, 255, 255];
    let strip = [red, red, blue, red, red, blue, red, red];
    let tex = upload_rgba8(8, 1, &strip.concat());
    let nearest = nearest_state(WrapMode::Repeat);
    // Chrome's strip for `u = 0.0, 0.125, ... , 0.875`, repeated over the next period.
    let expected = [true, true, false, true, true, false, true, true];
    let lit = |u: f32| red_u8(sample_2d_at(&tex, &nearest, u, 0.5)) > 127;
    for (i, want) in expected.iter().enumerate() {
        let u = i as f32 / 8.0;
        assert_eq!(lit(u), *want, "u = {u}");
        assert_eq!(lit(u + 1.0), *want, "u = {}", u + 1.0);
    }
    // `frac(u) = u - floor(u)` keeps whole texels for negative coordinates too.
    assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -1.0, 0.5)), 255);
    assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -0.125, 0.5)), 255);
    assert_eq!(red_u8(sample_2d_at(&tex, &nearest, -0.375, 0.5)), 0);
    // The 16-wide batch takes the same taps as the per-quad path.
    let mut out = [Lane16::zero(); 4];
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, nearest));
    let us = Lane16::from_array(core::array::from_fn(|i| i as f32 / 8.0));
    bound.sample_2d_16(
        0,
        &us,
        &Lane16::splat_f32(0.5),
        &Lane16::all_ones(),
        &mut out,
    );
    for (i, got) in out[0].to_array().iter().enumerate() {
        let u = i as f32 / 8.0;
        assert_eq!(
            red_u8(sample_2d_at(&tex, &nearest, u, 0.5)),
            red_u8([*got, 0.0, 0.0, 0.0]),
            "u = {u}"
        );
    }
    // Negative control: LINEAR keeps its half-texel offset and is untouched.
    let ramp: Vec<u8> = (0..8u8).flat_map(|x| [x * 32, 0, 0, 255]).collect();
    let ramp = upload_rgba8(8, 1, &ramp);
    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..nearest
    };
    assert_eq!(red_u8(sample_2d_at(&ramp, &linear, 0.5, 0.5)), 112);
    assert_eq!(red_u8(sample_2d_at(&ramp, &nearest, 0.5, 0.5)), 128);
}

/// Level-0-only samplers skip the LOD; they must match an explicit-LOD sample exactly.
#[test]
pub(super) fn single_level_fast_path_matches_explicit_lod() {
    let mut single = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut single, 8, 8);
    let mut multi = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut multi, 8, 8);
    push_float_level(&mut multi, 4, 4);
    push_float_level(&mut multi, 2, 2);

    // Interior, edge, wrap-crossing, and degenerate (uniform) quads.
    let quads = [
        ([0.1, 0.35, 0.1, 0.35], [0.1, 0.1, 0.35, 0.35]),
        ([0.0, 0.5, 0.25, 1.0], [0.75, 0.25, 0.0, 0.5]),
        ([1.25, -0.25, 0.5, 2.0], [-0.5, 1.5, 0.0, 0.75]),
        ([0.5, 0.5, 0.5, 0.5], [0.5, 0.5, 0.5, 0.5]),
        ([0.999, 1.001, 0.999, 1.001], [0.0, 0.0, 1.0, 1.0]),
    ];
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let filters = [
        (
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Nearest,
            FilterMode::Nearest,
            MipFilterMode::Nearest,
        ),
        (
            FilterMode::Linear,
            FilterMode::Nearest,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Nearest,
            FilterMode::Linear,
            MipFilterMode::Nearest,
        ),
        (FilterMode::Linear, FilterMode::Linear, MipFilterMode::None),
        (FilterMode::Linear, FilterMode::Nearest, MipFilterMode::None),
    ];
    for tex in [&single, &multi] {
        let (w, h) = tex.base_dims();
        for &(us, vs) in &quads {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
            let lod = quad_lod(u, v, w, h);
            for &(min_filter, mag_filter, mip_filter) in &filters {
                for &wrap_s in &wraps {
                    for &wrap_t in &wraps {
                        let state = SamplerState {
                            min_filter,
                            mag_filter,
                            mip_filter,
                            wrap_s,
                            wrap_t,
                            ..SamplerState::default()
                        };
                        let fast = tex.sample_2d(&state, u, v);
                        let explicit = tex.sample_2d_lod(&state, u, v, lod);
                        for ch in 0..4 {
                            assert_eq!(
                                fast[ch].to_bits(),
                                explicit[ch].to_bits(),
                                "{state:?} channel {ch} quad {us:?}/{vs:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A mixed min/mag sampler flips from mag to min exactly when rho crosses one.
#[test]
pub(super) fn mixed_filter_switches_at_rho_one() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut tex, 8, 8);
    let level = &tex.faces[0][0];
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    // A one-texel u step gives rho = 1; slightly larger minifies, smaller magnifies.
    let cases: [([f32; 4], bool); 3] = [
        ([0.25, 0.375, 0.25, 0.375], true),
        ([0.25, 0.376, 0.25, 0.376], false),
        ([0.25, 0.374, 0.25, 0.374], true),
    ];
    for mip_filter in [MipFilterMode::Linear, MipFilterMode::None] {
        let state = SamplerState {
            mip_filter,
            ..state
        };
        for (us, magnifies) in cases {
            let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
            let out = tex.sample_2d(&state, u, Lane4::splat_f32(0.25));
            let filter = if magnifies {
                FilterMode::Nearest
            } else {
                FilterMode::Linear
            };
            for lane in 0..4 {
                let want = sample_level(
                    level,
                    us[lane],
                    0.25,
                    filter,
                    WrapMode::ClampToEdge,
                    WrapMode::ClampToEdge,
                );
                for ch in 0..4 {
                    let got = out[ch].to_f32s()[lane];
                    assert_eq!(
                        got.to_bits(),
                        want[ch].to_bits(),
                        "{state:?} us {us:?} lane {lane} channel {ch}"
                    );
                }
            }
        }
    }
}

/// U8 fast paths match the explicit-LOD dispatch after quantization on a mixed quad.
#[test]
pub(super) fn single_level_u8_fast_path_matches_explicit_lod_bytes() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    let TexelData::U8(bytes) = paired_levels(8, 8).0.data else {
        unreachable!("paired_levels returns u8")
    };
    tex.upload_2d(
        0,
        0,
        8,
        8,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("u8 level");
    // Lanes 1-3 minify while lane 0 magnifies, exercising the mixed dispatch.
    let us = [0.5, 0.5, 0.5, 0.9];
    let vs = [0.5, 0.5, 0.5, 0.5];
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    let lod = quad_lod(u, v, 8, 8);
    for (min_filter, mag_filter, mip_filter) in [
        (
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Linear,
            FilterMode::Nearest,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Nearest,
            FilterMode::Linear,
            MipFilterMode::Nearest,
        ),
    ] {
        let state = SamplerState {
            min_filter,
            mag_filter,
            mip_filter,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let fast = tex.sample_2d(&state, u, v);
        let explicit = tex.sample_2d_lod(&state, u, v, lod);
        for ch in 0..4 {
            assert_eq!(
                fast[ch].to_u8x4(),
                explicit[ch].to_u8x4(),
                "{state:?} channel {ch}"
            );
        }
    }
}

/// Builds a six-face cube of `size x size` textured U8 level-0 faces.
pub(super) fn textured_cube(size: u32) -> Texture {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for levels in &mut tex.faces {
        let (level, _) = paired_levels(size, size);
        levels.push(level);
    }
    tex
}

/// A faithful copy of `sample_cube`'s explicit-LOD path, used as the reference.
pub(super) fn cube_explicit_lod(
    tex: &Texture,
    state: &SamplerState,
    xs: [f32; 4],
    ys: [f32; 4],
    zs: [f32; 4],
) -> [Lane4; 4] {
    let (w, h) = tex.base_dims();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    let x = Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]);
    let y = Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]);
    let z = Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]);
    let ls = cube_implicit_lod_quad(state, w, h, x, y, z).to_f32s();
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let c = tex.sample_face_lod(faces[lane], ss[lane], ts[lane], ls[lane], state);
        for (dst, src) in out.iter_mut().zip(c) {
            dst[lane] = src;
        }
    }
    lanes_from(out)
}

/// POT masks, NPOT `rem_euclid`, clamp and mirror must match the scalar path for
/// negative, fractional and large UVs under both filters.
#[test]
pub(super) fn quad_u8_fast_path_matches_scalar_for_large_uvs() {
    let coords: [f32; 17] = [
        -1_000_000.25,
        -123_456.75,
        -3.5,
        -1.5,
        -0.25,
        0.0,
        0.0625,
        1.0 / 3.0,
        0.5,
        0.75,
        0.999,
        1.0,
        1.25,
        2.0,
        3.5,
        123_456.75,
        1_000_000.25,
    ];
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(4u32, 4u32), (8, 2), (3, 5), (7, 3)] {
        let (level, _) = paired_levels(w, h);
        let TexelData::U8(bytes) = &level.data else {
            unreachable!("u8 level")
        };
        for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
            for &wrap_s in &wraps {
                for &wrap_t in &wraps {
                    for &s in &coords {
                        for &t in &coords {
                            let quad = sample_level_u8_quad(
                                bytes, w, h, [s; 4], [t; 4], filter, wrap_s, wrap_t,
                            );
                            let want = sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                            let tol = if filter == FilterMode::Linear {
                                FIXED_STEP
                            } else {
                                0.0
                            };
                            for ch in 0..4 {
                                for lane in 0..4 {
                                    assert_close(
                                        quad[ch].to_f32s()[lane],
                                        want[ch],
                                        tol,
                                        &format!(
                                            "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} \
                                                 ({s}, {t}) lane {lane} channel {ch}"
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
}

/// The 16-wide NPOT kernels must agree with the scalar `axis_taps` reference on every
/// edge coordinate, for odd dimensions and both filters, on host and `wasm32-wasip1`.
#[test]
pub(super) fn npot_batch_matches_scalar_axis_taps_for_odd_dims_and_edge_coords() {
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(3u32, 5u32), (7, 3), (17, 9), (360, 1)] {
        let tex = gradient(w, h);
        let TexelData::U8(bytes) = &tex.faces[0][0].data else {
            unreachable!("u8 level")
        };
        let pts: [(f32, f32); 9] = [
            (-2.5, -2.5),
            (-1.0, -1.0),
            (-1e-7, -1e-7),
            (-0.0, 0.0),
            (0.0, -0.0),
            (0.5 / w as f32, 0.5 / h as f32),
            (1.0 - 0.5 / w as f32, 1.0 - 0.5 / h as f32),
            (1.0, 1.0),
            (2.5, 2.5),
        ];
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
                    for chunk in pts.chunks(4) {
                        let u = lanes16(&core::array::from_fn::<[f32; 4], 4, _>(|q| {
                            [chunk.get(q).map_or(0.0, |p| p.0); 4]
                        }));
                        let v = lanes16(&core::array::from_fn::<[f32; 4], 4, _>(|q| {
                            [chunk.get(q).map_or(0.0, |p| p.1); 4]
                        }));
                        let mut batch = [Lane16::zero(); 4];
                        let mut batch_lod = [Lane16::zero(); 4];
                        bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                        bound.sample_2d_lod_16(
                            0,
                            &u,
                            &v,
                            &Lane16::zero(),
                            &Lane16::all_ones(),
                            &mut batch_lod,
                        );
                        for (q, &(s, t)) in chunk.iter().enumerate() {
                            let want = sample_level_u8(bytes, w, h, s, t, filter, wrap_s, wrap_t);
                            let tol = if filter == FilterMode::Linear {
                                FIXED_STEP
                            } else {
                                0.0
                            };
                            for c in 0..4 {
                                let case = format!(
                                    "{w}x{h} {filter:?} {wrap_s:?} {wrap_t:?} ({s}, {t}) q{q} c{c}"
                                );
                                assert_close(batch[c].0[q].to_f32s()[0], want[c], tol, &case);
                                assert_close(batch_lod[c].0[q].to_f32s()[0], want[c], tol, &case);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The NPOT tap rule must reproduce `axis_taps` exactly: same indices, same fraction.
#[test]
pub(super) fn npot_tap_rules_match_scalar_axis_taps_across_edge_coords() {
    let coords = [
        -3.9f32,
        -2.5,
        -1.0,
        -1e-7,
        -0.0,
        0.0,
        0.5 / 360.0,
        1.0 - 0.5 / 360.0,
        1.0,
        2.5,
        3.9,
    ];
    for &size in &[1u32, 3, 5, 7, 17, 360, 640] {
        for wrap in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            let axis = axis_wrap(size, wrap);
            let rule = TapRule::from_axis(axis);
            for &c in &coords {
                let Some((t0, t1, fr)) = fast_taps_rule(rule, Lane4::splat_f32(c)) else {
                    // Past the bounded fold the exact scalar path takes over.
                    assert!(c.abs() > 1.0, "{size} {wrap:?} {c} left the fast path");
                    continue;
                };
                let want = axis_taps(axis, c, size);
                let case = format!("{size} {wrap:?} {c}");
                assert_eq!(tap_array(t0)[0], want.0, "{case} left tap");
                assert_eq!(tap_array(t1)[0], want.1, "{case} right tap");
                // Between equal taps the fraction cannot change the sample; the one-texel
                // mirrored axis keeps the pre-existing POT convention there.
                if want.0 != want.1 {
                    assert!((fr.to_f32s()[0] - want.2).abs() <= 1e-6, "{case} frac");
                }
            }
        }
    }
}

/// The NPOT/array/upload fast paths must actually be selected, not just agree when the
/// scalar fallback runs: one assertion per resolver the routers call.
#[test]
pub(super) fn fast_path_resolvers_select_the_wide_kernels() {
    let state = SamplerState::default();
    // `sample_2d_16` routes on `any_fast_level`: NPOT for 3x5, POT for 4x4, none for sRGB.
    let npot = gradient(3, 5);
    let pot = gradient(4, 4);
    assert!(matches!(
        any_fast_level(&npot.faces[0][0], &state),
        Some(FastLevel::Npot(_))
    ));
    assert!(matches!(
        any_fast_level(&pot.faces[0][0], &state),
        Some(FastLevel::Pot(_))
    ));
    let srgb = upload_rgba8(3, 5, &[0u8; 60]);
    let mut srgb = srgb;
    srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
    assert!(
        any_fast_level(&srgb.faces[0][0], &state).is_none(),
        "sRGB decodes per texel"
    );
    // `sample_array_batch` routes on `uniform_array_layer`.
    let uniform = Lane16::splat_f32(1.0);
    let mixed = Lane16::from_array(core::array::from_fn(|i| (i % 3) as f32));
    assert_eq!(uniform_array_layer(&uniform, 0xF, 3), Some(1));
    assert_eq!(uniform_array_layer(&mixed, 0xF, 3), None);
    // `upload_2d_src` routes on `direct_upload`, one `None` per transform it must decode.
    let bytes = [7u8; 16];
    let plain = UnpackParams::default();
    assert!(direct_upload(
        2,
        2,
        TexFormat::Rgba8,
        SrcFormat::Rgba,
        TexDataType::UnsignedByte,
        Some(&bytes),
        plain,
        false
    )
    .is_some());
    for unpack in [
        UnpackParams {
            flip_y: true,
            ..plain
        },
        UnpackParams {
            premultiply_alpha: true,
            ..plain
        },
        UnpackParams {
            row_length: 3,
            ..plain
        },
        UnpackParams {
            skip_pixels: 1,
            ..plain
        },
        UnpackParams {
            skip_rows: 1,
            ..plain
        },
    ] {
        let got = direct_upload(
            2,
            2,
            TexFormat::Rgba8,
            SrcFormat::Rgba,
            TexDataType::UnsignedByte,
            Some(&bytes),
            unpack,
            false,
        );
        assert!(got.is_none(), "{unpack:?} must decode");
    }
    // A 2D upload ignores the 3D-only image state, so the contiguous copy still applies.
    for unpack in [
        UnpackParams {
            image_height: 8,
            ..plain
        },
        UnpackParams {
            skip_images: 1,
            ..plain
        },
    ] {
        assert!(
            direct_upload(
                2,
                2,
                TexFormat::Rgba8,
                SrcFormat::Rgba,
                TexDataType::UnsignedByte,
                Some(&bytes),
                unpack,
                false
            )
            .is_some(),
            "{unpack:?} is ignored on a 2D upload"
        );
        // Negative control: the same state forces the 3D decoder to walk images.
        assert!(
            direct_upload(
                2,
                2,
                TexFormat::Rgba8,
                SrcFormat::Rgba,
                TexDataType::UnsignedByte,
                Some(&bytes),
                unpack,
                true
            )
            .is_none(),
            "{unpack:?} must decode a 3D upload"
        );
    }
    assert!(
        direct_upload(
            2,
            2,
            TexFormat::Rgba8,
            SrcFormat::Rgb,
            TexDataType::UnsignedByte,
            Some(&bytes),
            plain,
            false
        )
        .is_none(),
        "a non-RGBA source expands channels"
    );
}

/// A short buffer must keep the zero-filling path: no panic, same as the scalar reference.
#[test]
pub(super) fn truncated_u8_level_falls_back_to_zero_fill() {
    // Two texels for a 4x4 level, so every tap past index 1 reads as zero.
    let bytes = [255u8, 0, 0, 255, 0, 255, 0, 255];
    for &filter in &[FilterMode::Nearest, FilterMode::Linear] {
        let quad = sample_level_u8_quad(
            &bytes,
            4,
            4,
            [0.5; 4],
            [0.5; 4],
            filter,
            WrapMode::Repeat,
            WrapMode::Repeat,
        );
        let want = sample_level_u8(
            &bytes,
            4,
            4,
            0.5,
            0.5,
            filter,
            WrapMode::Repeat,
            WrapMode::Repeat,
        );
        for ch in 0..4 {
            assert_eq!(
                quad[ch].to_bits(),
                [want[ch].to_bits(); 4],
                "{filter:?} channel {ch}"
            );
        }
    }
}

/// The non-mipmapped cube fast path must equal the explicit-LOD path it replaces.
#[test]
pub(super) fn cube_non_mipmapped_fast_path_matches_explicit_lod() {
    let tex = textured_cube(4);
    let directions: [([f32; 4], [f32; 4], [f32; 4]); 3] = [
        (
            [1.0, -1.0, 0.5, -0.5],
            [0.25, 0.75, -0.25, 0.5],
            [1.5, -0.5, 0.0, 2.0],
        ),
        (
            [0.1, 0.2, 0.3, 0.4],
            [-0.4, -0.3, -0.2, -0.1],
            [0.9, -0.9, 0.5, -0.5],
        ),
        (
            [1e3, -1e3, 0.5, -0.5],
            [0.0, 0.0, 1e3, -1e3],
            [1.0, 1.0, 0.0, 0.0],
        ),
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
    for &(min_filter, mag_filter) in &filters {
        for &wrap_s in &wraps {
            for &wrap_t in &wraps {
                let state = SamplerState {
                    min_filter,
                    mip_filter: MipFilterMode::None,
                    mag_filter,
                    wrap_s,
                    wrap_t,
                    ..SamplerState::default()
                };
                for (xs, ys, zs) in directions {
                    let got = tex.sample_cube(
                        &state,
                        Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
                        Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
                        Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
                    );
                    let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
                    let tol =
                        if min_filter == FilterMode::Linear || mag_filter == FilterMode::Linear {
                            FIXED_STEP
                        } else {
                            0.0
                        };
                    for ch in 0..4 {
                        for lane in 0..4 {
                            assert_close(
                                got[ch].to_f32s()[lane],
                                want[ch].to_f32s()[lane],
                                tol,
                                &format!(
                                    "{state:?} dir {xs:?}/{ys:?}/{zs:?} lane {lane} \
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

/// A mip filter must still select mip 1 when the fast path does not apply.
#[test]
pub(super) fn cube_mipmapped_sampling_still_selects_levels() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for levels in &mut tex.faces {
        levels.push(MipLevel {
            width: 8,
            height: 8,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new([255u8, 0, 0, 255].repeat(64))),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        });
        levels.push(MipLevel {
            width: 4,
            height: 4,
            depth: 1,
            format: TexFormat::Rgba8,
            data: TexelData::U8(Rc::new([0u8, 255, 0, 255].repeat(16))),
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        });
    }
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    // All four directions stay on +Z; rx spans enough of the 8-texel face to reach mip 1.
    let xs = [-0.2, 0.0, 0.2, 0.24];
    let out = tex.sample_cube(
        &state,
        Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
        Lane4::zero(),
        Lane4::splat_f32(0.25),
    );
    let lane0 = [
        out[0].to_f32s()[0],
        out[1].to_f32s()[0],
        out[2].to_f32s()[0],
        out[3].to_f32s()[0],
    ];
    assert_texel(lane0, [0, 255, 0, 255]);
}

/// Opaque ramp with a full box-filtered mip chain, so LOD changes pick distinct texels.
pub(super) fn mipmapped_ramp(size: u32) -> Texture {
    let mut bytes = Vec::new();
    for y in 0..size {
        for x in 0..size {
            let rgba = [((x * 17) % 256) as u8, ((y * 29) % 256) as u8, 64, 255];
            bytes.extend_from_slice(&rgba);
        }
    }
    let mut tex = upload_rgba8(size, size, &bytes);
    tex.generate_mipmaps();
    tex
}

/// Six textured cube faces with three levels each, distinct per face and level.
pub(super) fn mipmapped_cube(size: u32) -> Texture {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for levels in &mut tex.faces {
        let (mut w, mut h) = (size, size);
        for _ in 0..3 {
            let (level, _) = paired_levels(w, h);
            levels.push(level);
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
    }
    tex
}

/// A 2x2 direction grid on one cube face: `a` steps in x, `b` steps in y.
pub(super) fn face_quad(
    face: usize,
    a0: f32,
    b0: f32,
    da: f32,
    db: f32,
) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let a = [a0, a0 + da, a0, a0 + da];
    let b = [b0, b0, b0 + db, b0 + db];
    let mut xs = [0.0f32; 4];
    let mut ys = [0.0f32; 4];
    let mut zs = [0.0f32; 4];
    for lane in 0..4 {
        let (x, y, z) = match face {
            0 => (1.0, a[lane], b[lane]),
            1 => (-1.0, a[lane], b[lane]),
            2 => (a[lane], 1.0, b[lane]),
            3 => (a[lane], -1.0, b[lane]),
            4 => (a[lane], b[lane], 1.0),
            _ => (a[lane], b[lane], -1.0),
        };
        xs[lane] = x;
        ys[lane] = y;
        zs[lane] = z;
    }
    (xs, ys, zs)
}

/// Jittered SSAO-style UVs straddle a mip boundary between the quad rows.
#[test]
pub(super) fn sample_2d_jittered_uvs_stay_simd_and_match_uniform_mip() {
    let tex = mipmapped_ramp(16);
    assert_eq!(tex.mip_count(), 5);
    let us = [0.3, 0.31, 0.3, 0.5];
    let vs = [0.3, 0.3, 0.32, 0.32];
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    let (w, h) = tex.base_dims();
    let lod = quad_lod_uniform(u, v, w, h);
    // The top row magnifies while the bottom row minifies, so the quad spans mips.
    assert!(lod > 1.0 && lod < 2.0, "lod = {lod}");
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
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::MirroredRepeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
    ];
    for state in states {
        let got = tex.sample_2d(&state, u, v);
        let want = tex.sample_2d_lod(&state, u, v, Lane4::splat_f32(lod));
        for ch in 0..4 {
            for lane in 0..4 {
                let (a, b) = (got[ch].to_f32s()[lane], want[ch].to_f32s()[lane]);
                assert!(
                    a.is_finite() && (0.0..=1.0).contains(&a),
                    "{state:?} {ch}/{lane}: {a}"
                );
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "{state:?} {ch}/{lane}: {a} vs {b}"
                );
            }
        }
    }
    // The old per-lane fallback mixes mip 0 (lane 0) with mips 1/2, so it must differ.
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let uniform = tex.sample_2d(&state, u, v);
    let per_lane = tex.sample_2d_lod(&state, u, v, quad_lod(u, v, w, h));
    let differs = (0..4).any(|lane| {
        (0..4).any(|ch| {
            uniform[ch].to_f32s()[lane].to_bits() != per_lane[ch].to_f32s()[lane].to_bits()
        })
    });
    assert!(
        differs,
        "sample_2d must use one uniform quad LOD, not per-lane LODs"
    );
}

/// A same-face quad must equal the per-lane reference on every face and mip mode.
#[test]
pub(super) fn sample_cube_same_face_matches_scalar_reference() {
    let non_mip = textured_cube(8);
    let mip = mipmapped_cube(8);
    let states = [
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::MirroredRepeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::MirroredRepeat,
            wrap_t: WrapMode::MirroredRepeat,
            ..SamplerState::default()
        },
    ];
    for tex in [&non_mip, &mip] {
        for state in states {
            for face in 0..6 {
                let (xs, ys, zs) = face_quad(face, -0.3, -0.2, 0.4, 0.4);
                let got = tex.sample_cube(
                    &state,
                    Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
                    Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
                    Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
                );
                let want = cube_explicit_lod(tex, &state, xs, ys, zs);
                for ch in 0..4 {
                    for lane in 0..4 {
                        let (a, b) = (got[ch].to_f32s()[lane], want[ch].to_f32s()[lane]);
                        assert_close(
                            a,
                            b,
                            FIXED_STEP,
                            &format!("{state:?} face {face} {ch}/{lane}"),
                        );
                    }
                }
            }
        }
    }
}

/// Negative control: a quad across the +X/+Y seam must still sample both faces.
#[test]
pub(super) fn sample_cube_cross_face_seam_still_samples_both_faces() {
    let xs = [1.0, 0.2, 1.0, 0.3];
    let ys = [0.2, 1.0, 0.3, 1.0];
    let zs = [0.1, 0.1, 0.1, 0.1];
    let colors: [[u8; 4]; 6] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 255, 255, 255],
    ];
    let mut solid = Texture::new(TextureTarget::CubeMap);
    for (face, color) in colors.iter().enumerate() {
        solid
            .upload_2d(
                face,
                0,
                8,
                8,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&color.repeat(64)),
                UnpackParams::default(),
            )
            .expect("solid face");
    }
    let state = SamplerState::default();
    let out = solid.sample_cube(
        &state,
        Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
        Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
        Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
    );
    let lane = |l: usize| {
        [
            out[0].to_f32s()[l],
            out[1].to_f32s()[l],
            out[2].to_f32s()[l],
            out[3].to_f32s()[l],
        ]
    };
    assert_texel(lane(0), colors[0]);
    assert_texel(lane(1), colors[2]);
    assert_texel(lane(2), colors[0]);
    assert_texel(lane(3), colors[2]);

    // The per-lane fallback must also match the scalar reference on a mipmapped cube.
    let tex = mipmapped_cube(8);
    for mip_filter in [
        MipFilterMode::None,
        MipFilterMode::Nearest,
        MipFilterMode::Linear,
    ] {
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let got = tex.sample_cube(
            &state,
            Lane4::from_f32s(xs[0], xs[1], xs[2], xs[3]),
            Lane4::from_f32s(ys[0], ys[1], ys[2], ys[3]),
            Lane4::from_f32s(zs[0], zs[1], zs[2], zs[3]),
        );
        let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
        for ch in 0..4 {
            for l in 0..4 {
                let (a, b) = (got[ch].to_f32s()[l], want[ch].to_f32s()[l]);
                assert_close(a, b, FIXED_STEP, &format!("{state:?} {ch}/{l}"));
            }
        }
    }
}

/// Reads lane 0 of a quad color as `[r, g, b, a]`.
pub(super) fn lane0(out: [Lane4; 4]) -> [f32; 4] {
    [
        out[0].to_f32s()[0],
        out[1].to_f32s()[0],
        out[2].to_f32s()[0],
        out[3].to_f32s()[0],
    ]
}

#[test]
pub(super) fn depth_and_float_format_decoding() {
    for gl in [0x1902u32, 0x81A5, 0x81A6, 0x8CAC] {
        assert_eq!(TexFormat::from_gl(gl), Some(TexFormat::Depth32F), "{gl:#x}");
    }
    assert_eq!(TexFormat::from_gl(0x88F0), Some(TexFormat::Depth24Stencil8));
    assert_eq!(TexFormat::from_gl(0x84F9), Some(TexFormat::Depth24Stencil8));
    assert_eq!(TexFormat::from_gl(0x8C41), Some(TexFormat::Srgb8));
    assert_eq!(TexFormat::from_gl(0x8C43), Some(TexFormat::Srgb8Alpha8));
    assert_eq!(TexFormat::from_gl(0x8815), Some(TexFormat::Rgba32F));
    assert_eq!(TexFormat::from_gl(0x881B), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x822D), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x822E), Some(TexFormat::R32F));
    assert_eq!(TexFormat::from_gl(0x822F), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x8230), Some(TexFormat::Rg32F));
    assert_eq!(TexFormat::from_gl(0x8F94), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x8059), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x8C3A), Some(TexFormat::Rgba16F));
    assert_eq!(TexFormat::from_gl(0x8C3D), Some(TexFormat::Rgba16F));
    assert!(TexFormat::Depth32F.is_depth());
    assert!(TexFormat::Depth32F.is_float());
    assert!(!TexFormat::Rgba32F.is_depth());
    assert!(!TexFormat::Rgba8.is_float());
    assert_eq!(TexFormat::Depth32F.channels(), 1);

    // A `DEPTH_COMPONENT` float upload repeats depth across `rgb` and keeps alpha 1.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&0.5f32.to_le_bytes());
    bytes.extend_from_slice(&0.25f32.to_le_bytes());
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        2,
        1,
        TexFormat::Depth32F,
        TexDataType::Float,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("depth upload");
    assert!(tex.is_float);
    let (_, _, rgba) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(rgba, vec![128, 128, 128, 255, 64, 64, 64, 255]);
}

#[test]
pub(super) fn upload_rgba32f_and_copy_level_roundtrip() {
    let rgba: Vec<f32> = (0..16).map(|i| i as f32 * 0.125).collect();
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_rgba32f(0, 0, 2, 2, &rgba).expect("float upload");
    assert_eq!(tex.level_is_float(0, 0), Some(true));
    assert_eq!(tex.level_bytes(0, 0), rgba.len() * 4);
    assert!(tex.has_level(0, 0));
    assert!(!tex.has_level(0, 1));

    let mut out = vec![0.0f32; 16];
    assert!(tex.copy_level_rgba32f(0, 0, &mut out));
    assert_eq!(out, rgba);

    // A short destination reports failure and leaves the caller's buffer untouched.
    let mut short = vec![-1.0f32; 15];
    assert!(!tex.copy_level_rgba32f(0, 0, &mut short));
    assert!(short.iter().all(|v| *v == -1.0));
    assert!(!tex.copy_level_rgba32f(0, 1, &mut out));
    assert!(!tex.copy_level_rgba8(0, 1, &mut [0u8; 16]));

    // A short source is rejected before any level is installed.
    assert_eq!(
        tex.upload_rgba32f(0, 1, 2, 2, &rgba[..15]),
        Err("upload_rgba32f source too short")
    );
    assert!(!tex.has_level(0, 1));

    let mut bytes = vec![0u8; 16];
    assert!(tex.copy_level_rgba8(0, 0, &mut bytes));
    assert_eq!(&bytes[..8], &[0, 32, 64, 96, 128, 159, 191, 223]);
}

#[test]
pub(super) fn upload_depth_f32_roundtrip_and_reads_depth_in_rgb() {
    let depth = [0.25f32, 0.5, 0.75, 1.0];
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_depth_f32(0, 0, 2, 2, &depth)
        .expect("depth upload");
    assert_eq!(tex.level_is_float(0, 0), Some(true));
    assert!(tex.is_float);
    // Depth packs one f32 per texel, so this 2x2 level is 16 bytes, not 64.
    assert_eq!(tex.level_bytes(0, 0), 4 * 4);

    let mut out = vec![0.0f32; 4];
    assert!(tex.copy_level_depth_f32(0, 0, &mut out));
    assert_eq!(out, depth);
    assert!(!tex.copy_level_depth_f32(0, 0, &mut out[..3]));
    assert!(!tex.copy_level_depth_f32(0, 1, &mut out));

    // Depth is stored as `[d, d, d, 1]`, so both `.r` and `.rgb` read the depth.
    let mut rgba = vec![0.0f32; 16];
    assert!(tex.copy_level_rgba32f(0, 0, &mut rgba));
    assert_eq!(&rgba[..4], &[0.25, 0.25, 0.25, 1.0]);

    let state = nearest_state(WrapMode::ClampToEdge);
    let c = sample_2d_at(&tex, &state, 0.25, 0.25);
    assert_eq!(c, [0.25, 0.25, 0.25, 1.0]);
    let c = sample_2d_at(&tex, &state, 0.75, 0.25);
    assert_eq!(c, [0.5, 0.5, 0.5, 1.0]);

    assert_eq!(
        tex.upload_depth_f32(0, 1, 2, 2, &depth[..3]),
        Err("upload_depth_f32 source too short")
    );
    assert!(!tex.has_level(0, 1));
}

/// A top-down plane whose texel `(row, col)` is distinct per row and channel.
pub(super) fn plane_rgba8(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    for row in 0..height {
        for col in 0..width {
            let v = (row * 16 + col) as u8;
            bytes.extend_from_slice(&[v, v.wrapping_add(1), v.wrapping_add(2), 255]);
        }
    }
    bytes
}

/// A top-down RGBA32F plane whose texel `(row, col)` is distinct per row and channel.
pub(super) fn plane_rgba32f(width: u32, height: u32) -> Vec<f32> {
    let mut floats = Vec::new();
    for row in 0..height {
        for col in 0..width {
            let v = (row * 8 + col) as f32;
            floats.extend_from_slice(&[v, v + 0.125, v + 0.25, v + 0.375]);
        }
    }
    floats
}

#[test]
pub(super) fn flipped_rgba8_upload_and_copy_round_trip_rows() {
    let (w, h) = (3u32, 4u32);
    let plane = plane_rgba8(w, h);
    let row = (w * 4) as usize;
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d_flipped(0, 0, w, h, &plane);

    // Texture row 0 is the plane's last row, and the last texture row the plane's first.
    let mut level = vec![0u8; plane.len()];
    assert!(tex.copy_level_rgba8(0, 0, &mut level));
    assert_eq!(&level[..row], &plane[3 * row..4 * row]);
    assert_eq!(&level[3 * row..4 * row], &plane[..row]);

    // Copying back out in plane order restores the uploaded plane.
    let mut back = vec![0u8; plane.len()];
    assert!(tex.copy_level_rgba8_flipped(0, 0, &mut back));
    assert_eq!(back, plane);

    // A short or missing destination fails and stays untouched.
    let mut short = vec![7u8; plane.len() - 1];
    assert!(!tex.copy_level_rgba8_flipped(0, 0, &mut short));
    assert!(short.iter().all(|b| *b == 7));
    assert!(!tex.copy_level_rgba8_flipped(0, 1, &mut back));

    // Negative control: an unflipped upload stores the plane as-is, so reading it back
    // in plane order reverses the rows.
    let mut plain = Texture::new(TextureTarget::Tex2D);
    plain
        .upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&plane),
            UnpackParams::default(),
        )
        .expect("plain upload");
    let mut unflipped = vec![0u8; plane.len()];
    assert!(plain.copy_level_rgba8_flipped(0, 0, &mut unflipped));
    assert_eq!(&unflipped[..row], &plane[3 * row..4 * row]);
    assert_ne!(unflipped, plane);

    // Out-of-range face and level are ignored instead of panicking.
    tex.upload_2d_flipped(1, 0, w, h, &plane);
    tex.upload_2d_flipped(0, 40, w, h, &plane);
    assert_eq!(tex.mip_count(), 1);
}

#[test]
pub(super) fn flipped_rgba32f_upload_and_copy_round_trip_rows() {
    let (w, h) = (2u32, 3u32);
    let plane = plane_rgba32f(w, h);
    let row = (w * 4) as usize;
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_rgba32f_flipped(0, 0, w, h, &plane);

    let mut level = vec![0.0f32; plane.len()];
    assert!(tex.copy_level_rgba32f(0, 0, &mut level));
    assert_eq!(&level[..row], &plane[2 * row..3 * row]);
    assert_eq!(&level[2 * row..3 * row], &plane[..row]);

    let mut back = vec![0.0f32; plane.len()];
    assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut back));
    assert_eq!(back, plane);

    let mut short = vec![-1.0f32; plane.len() - 1];
    assert!(!tex.copy_level_rgba32f_flipped(0, 0, &mut short));
    assert!(short.iter().all(|v| *v == -1.0));

    // Out-of-range level and a short source are ignored instead of panicking.
    tex.upload_rgba32f_flipped(0, 40, w, h, &plane);
    tex.upload_rgba32f_flipped(0, 1, w, h, &plane[..plane.len() - 1]);
    assert_eq!(tex.mip_count(), 1);
}

/// Flipped RGBA16F copy decodes every half bit pattern bit-exactly through the SIMD path.
#[test]
pub(super) fn flipped_rgba16f_copy_decodes_every_half_pattern() {
    let (w, h) = (128u32, 128u32);
    let half: Vec<u16> = (0..=0xffffu32).map(|v| v as u16).collect();
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.faces[0].push(MipLevel {
        width: w,
        height: h,
        depth: 1,
        format: TexFormat::Rgba16F,
        data: TexelData::F16(Rc::new(half)),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
    let mut out = vec![0.0f32; (w * h * 4) as usize];
    assert!(tex.copy_level_rgba32f_flipped(0, 0, &mut out));
    for row in 0..h as usize {
        for col in 0..w as usize {
            let src_texel = (h as usize - 1 - row) * w as usize + col;
            let dst_texel = row * w as usize + col;
            for ch in 0..4 {
                let pattern = (src_texel * 4 + ch) as u16;
                let want = f16_to_f32(pattern);
                assert_eq!(
                    out[dst_texel * 4 + ch].to_bits(),
                    want.to_bits(),
                    "row {row} col {col} ch {ch} half {pattern:#06x}"
                );
            }
        }
    }
}

#[test]
pub(super) fn flipped_depth_upload_and_copy_round_trip_rows() {
    let (w, h) = (3u32, 2u32);
    let plane: Vec<f32> = (0..(w * h)).map(|i| i as f32 * 0.125).collect();
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_depth_f32_flipped(0, 0, w, h, &plane);

    let mut level = vec![0.0f32; plane.len()];
    assert!(tex.copy_level_depth_f32(0, 0, &mut level));
    assert_eq!(&level[..3], &plane[3..6]);
    assert_eq!(&level[3..6], &plane[..3]);

    let mut back = vec![0.0f32; plane.len()];
    assert!(tex.copy_level_depth_f32_flipped(0, 0, &mut back));
    assert_eq!(back, plane);

    // The flipped depth upload still stores `[d, d, d, 1]` in texture row order.
    let mut rgba = vec![0.0f32; (w * h * 4) as usize];
    assert!(tex.copy_level_rgba32f(0, 0, &mut rgba));
    assert_eq!(&rgba[..4], &[0.375, 0.375, 0.375, 1.0]);

    assert!(!tex.copy_level_depth_f32_flipped(0, 0, &mut back[..3]));
    tex.upload_depth_f32_flipped(0, 40, w, h, &plane);
    tex.upload_depth_f32_flipped(0, 1, w, h, &plane[..plane.len() - 1]);
    assert_eq!(tex.mip_count(), 1);
}

#[test]
pub(super) fn flipped_uploads_reuse_existing_level_buffers_on_repeated_frames() {
    let (w, h) = (4u32, 3u32);
    let first8 = plane_rgba8(w, h);
    let second8: Vec<u8> = first8.iter().map(|v| v.wrapping_add(17)).collect();

    let mut rgba8 = Texture::new(TextureTarget::Tex2D);
    rgba8.upload_2d_flipped(0, 0, w, h, &first8);
    let TexelData::U8(d0) = &rgba8.faces[0][0].data else {
        panic!("expected U8")
    };
    let ptr8 = d0.as_ptr() as usize;
    rgba8.upload_2d_flipped(0, 0, w, h, &second8);
    let TexelData::U8(d1) = &rgba8.faces[0][0].data else {
        panic!("expected U8")
    };
    assert_eq!(d1.as_ptr() as usize, ptr8, "rgba8 buffer reused");
    assert_eq!(rgba8.level_format(0, 0), Some(TexFormat::Rgba8));
    assert!(!rgba8.is_float);
    let mut back8 = vec![0u8; second8.len()];
    assert!(rgba8.copy_level_rgba8_flipped(0, 0, &mut back8));
    assert_eq!(back8, second8);

    let mut srgb = Texture::new(TextureTarget::Tex2D);
    srgb.upload_2d(
        0,
        0,
        w,
        h,
        TexFormat::Srgb8Alpha8,
        TexDataType::UnsignedByte,
        Some(&first8),
        UnpackParams::default(),
    )
    .expect("srgb upload");
    let TexelData::U8(s0) = &srgb.faces[0][0].data else {
        panic!("expected U8")
    };
    let sptr = s0.as_ptr() as usize;
    srgb.upload_2d_flipped(0, 0, w, h, &second8);
    let TexelData::U8(s1) = &srgb.faces[0][0].data else {
        panic!("expected U8")
    };
    assert_eq!(s1.as_ptr() as usize, sptr, "srgb buffer reused");
    assert_eq!(srgb.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));

    let firstf = plane_rgba32f(w, h);
    let secondf: Vec<f32> = firstf.iter().map(|v| v + 3.0).collect();
    let mut rgba32 = Texture::new(TextureTarget::Tex2D);
    rgba32.upload_rgba32f_flipped(0, 0, w, h, &firstf);
    let TexelData::F32(f0) = &rgba32.faces[0][0].data else {
        panic!("expected F32")
    };
    let ptrf = f0.as_ptr() as usize;
    rgba32.upload_rgba32f_flipped(0, 0, w, h, &secondf);
    let TexelData::F32(f1) = &rgba32.faces[0][0].data else {
        panic!("expected F32")
    };
    assert_eq!(f1.as_ptr() as usize, ptrf, "rgba32f buffer reused");
    assert_eq!(rgba32.level_format(0, 0), Some(TexFormat::Rgba32F));
    assert!(rgba32.is_float);
    let mut backf = vec![0.0f32; secondf.len()];
    assert!(rgba32.copy_level_rgba32f_flipped(0, 0, &mut backf));
    assert_eq!(backf, secondf);

    let mut rgba16 = Texture::new(TextureTarget::Tex2D);
    rgba16.upload_rgba16f_flipped(0, 0, w, h, &firstf);
    let TexelData::F16(h0) = &rgba16.faces[0][0].data else {
        panic!("expected F16")
    };
    let ptrh = h0.as_ptr() as usize;
    rgba16.upload_rgba16f_flipped(0, 0, w, h, &secondf);
    let TexelData::F16(h1) = &rgba16.faces[0][0].data else {
        panic!("expected F16")
    };
    assert_eq!(h1.as_ptr() as usize, ptrh, "rgba16f buffer reused");
    assert_eq!(rgba16.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert!(rgba16.is_float);
    let want_half: Vec<u16> = (0..h)
        .rev()
        .flat_map(|row| {
            let src = (row * w * 4) as usize;
            secondf[src..src + (w * 4) as usize]
                .iter()
                .map(|v| f32_to_f16(*v))
        })
        .collect();
    assert_eq!(h1.as_slice(), want_half.as_slice());
    let mut back16 = vec![0.0f32; secondf.len()];
    assert!(rgba16.copy_level_rgba32f_flipped(0, 0, &mut back16));
    assert_eq!(back16, secondf);

    let firstd: Vec<f32> = (0..(w * h)).map(|i| i as f32 * 0.125).collect();
    let secondd: Vec<f32> = firstd.iter().map(|v| v + 1.5).collect();
    let mut depth = Texture::new(TextureTarget::Tex2D);
    depth.upload_depth_f32_flipped(0, 0, w, h, &firstd);
    let TexelData::Depth(d0) = &depth.faces[0][0].data else {
        panic!("expected Depth")
    };
    let ptrd = d0.as_ptr() as usize;
    depth.upload_depth_f32_flipped(0, 0, w, h, &secondd);
    let TexelData::Depth(d1) = &depth.faces[0][0].data else {
        panic!("expected Depth")
    };
    assert_eq!(d1.as_ptr() as usize, ptrd, "depth buffer reused");
    assert_eq!(depth.level_format(0, 0), Some(TexFormat::Depth32F));
    assert!(depth.is_float);
    let mut backd = vec![0.0f32; secondd.len()];
    assert!(depth.copy_level_depth_f32_flipped(0, 0, &mut backd));
    assert_eq!(backd, secondd);

    // Negative control: a new size replaces the level instead of reusing its buffer.
    rgba16.upload_rgba16f_flipped(0, 0, 3, 2, &[1.0f32; 3 * 2 * 4]);
    assert_eq!(rgba16.level_dims(0, 0), Some((3, 2)));
    assert_eq!(rgba16.level_bytes(0, 0), 3 * 2 * 4 * 2);
}

#[test]
pub(super) fn unpack_row_length_skip_pixels_and_skip_rows() {
    // A 4-wide source holding a 2x2 patch at (1, 1), with `row_length = 4`.
    let mut source = Vec::new();
    for i in 0..12u8 {
        source.extend_from_slice(&[i, i, i, 255]);
    }
    let unpack = UnpackParams {
        row_length: 4,
        skip_pixels: 1,
        skip_rows: 1,
        ..UnpackParams::default()
    };
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&source),
        unpack,
    )
    .expect("skewed upload");
    let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(
        data,
        vec![5, 5, 5, 255, 6, 6, 6, 255, 9, 9, 9, 255, 10, 10, 10, 255]
    );

    // Negative control: without the skew the same source yields the top-left patch.
    let mut plain = Texture::new(TextureTarget::Tex2D);
    plain
        .upload_2d(
            0,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&source),
            UnpackParams {
                alignment: 1,
                ..UnpackParams::default()
            },
        )
        .expect("plain upload");
    let (_, _, data) = plain.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(&data[..4], &[0, 0, 0, 255]);
    assert_eq!(&data[12..16], &[3, 3, 3, 255]);

    // `sub_image_2d` honors the same skew when it replaces a sub-rectangle.
    let mut sub = upload_rgba8(4, 4, &[0u8; 64]);
    sub.sub_image_2d(
        0,
        0,
        1,
        1,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        &source,
        unpack,
    )
    .expect("skewed sub image");
    let (_, _, data) = sub.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(&data[20..24], &[5, 5, 5, 255]);
    assert_eq!(&data[24..28], &[6, 6, 6, 255]);
    assert_eq!(&data[36..40], &[9, 9, 9, 255]);
    assert_eq!(&data[40..44], &[10, 10, 10, 255]);
}

#[test]
pub(super) fn sub_image_2d_out_of_bounds_returns_error_and_keeps_texels() {
    let mut tex = upload_rgba8(4, 4, &[7u8; 64]);
    let before = tex.copy_rgba8(0, 0).expect("level 0").2;
    let patch = [255u8; 8];
    for (x, y, w, h) in [(3, 0, 2, 1), (0, 3, 1, 2), (4, 0, 1, 1), (1, 1, 4096, 1)] {
        let got = tex.sub_image_2d(
            0,
            0,
            x,
            y,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            &patch,
            UnpackParams::default(),
        );
        assert_eq!(got, Err("sub_image_2d out of bounds"), "({x}, {y}) {w}x{h}");
        assert_eq!(tex.copy_rgba8(0, 0).expect("level 0").2, before);
    }

    // Negative control: the last fully in-bounds rectangle still writes.
    tex.sub_image_2d(
        0,
        0,
        2,
        2,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        &[255u8; 16],
        UnpackParams::default(),
    )
    .expect("in bounds");
    let (_, _, data) = tex.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(&data[40..44], &[255, 255, 255, 255]);
    assert_eq!(&data[60..64], &[255, 255, 255, 255]);
    assert_eq!(&data[0..4], &[7, 7, 7, 7]);
}

#[test]
pub(super) fn is_complete_checks_mips_cube_faces_and_webgl1_npot_rules() {
    let mut tex = upload_rgba8(4, 4, &[255u8; 64]);
    assert!(tex.is_complete(false));
    assert!(tex.is_complete(true));

    // A mip filter without a chain is incomplete until every level exists.
    tex.sampler.mip_filter = MipFilterMode::Nearest;
    assert!(
        !tex.is_complete(true),
        "a missing mip chain must be incomplete"
    );
    tex.generate_mipmaps();
    assert!(tex.is_complete(true));
    assert!(tex.is_complete(false));

    // WebGL 1 rejects NPOT repeat, and accepts it once both axes clamp.
    let mut npot = upload_rgba8(3, 3, &[255u8; 36]);
    assert!(
        !npot.is_complete(false),
        "NPOT repeat must be incomplete in WebGL 1"
    );
    assert!(npot.is_complete(true));
    npot.sampler.wrap_s = WrapMode::ClampToEdge;
    assert!(
        !npot.is_complete(false),
        "one repeating NPOT axis must stay incomplete"
    );
    npot.sampler.wrap_t = WrapMode::ClampToEdge;
    assert!(npot.is_complete(false));
    npot.sampler.mip_filter = MipFilterMode::Linear;
    assert!(
        !npot.is_complete(false),
        "NPOT with a mip filter must stay incomplete"
    );

    // A cube map needs all six faces, matching sizes and a square base.
    let mut cube = Texture::new(TextureTarget::CubeMap);
    for face in 0..5 {
        cube.upload_2d(
            face,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8; 16]),
            UnpackParams::default(),
        )
        .expect("face");
    }
    assert!(
        !cube.is_complete(true),
        "a missing cube face must be incomplete"
    );
    cube.upload_2d(
        5,
        0,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[255u8; 16]),
        UnpackParams::default(),
    )
    .expect("face 5");
    assert!(cube.is_complete(true));
    cube.upload_2d(
        5,
        0,
        2,
        4,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[255u8; 32]),
        UnpackParams::default(),
    )
    .expect("face 5 resize");
    assert!(
        !cube.is_complete(true),
        "mismatched cube faces must be incomplete"
    );

    let mut tall = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        tall.upload_2d(
            face,
            0,
            2,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8; 32]),
            UnpackParams::default(),
        )
        .expect("tall face");
    }
    assert!(
        !tall.is_complete(true),
        "a non-square cube face must be incomplete"
    );
}

#[test]
pub(super) fn tex_image_at_level_one_leaves_an_empty_level_zero() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        1,
        32,
        32,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        None,
        UnpackParams::default(),
    )
    .expect("level 1 upload");
    // Level 0 stays a reserved `0x0` slot: no invented dimensions, no texel bytes.
    assert_eq!(tex.mip_count(), 2, "the level 0 slot must exist");
    assert_eq!(tex.base_dims(), (0, 0), "level 0 must not be invented");
    assert_eq!(tex.level_bytes(0, 0), 0, "level 0 must hold no pixels");
    assert_eq!(tex.level_bytes(0, 1), 32 * 32 * 4);
    assert_eq!(
        tex.byte_size(),
        32 * 32 * 4,
        "only the uploaded level is priced"
    );
    assert!(!tex.is_complete(true), "a 0x0 base level is incomplete");
    assert!(!tex.is_complete(false), "a 0x0 base level is incomplete");
    // Sampling the incomplete chain is the GL clear value, never a panic or a divide.
    let u = Lane4::splat_f32(0.25);
    let v = Lane4::splat_f32(0.25);
    for mip_filter in [MipFilterMode::None, MipFilterMode::Linear] {
        let state = SamplerState {
            mip_filter,
            ..SamplerState::default()
        };
        let black = tex.sample_2d(&state, u, v);
        assert_eq!(black[3].to_f32s(), [1.0; 4], "alpha stays opaque");
        assert_eq!(black[0].to_f32s(), [0.0; 4], "red stays black");
    }
    // `generate_mipmaps` cannot derive a chain from a `0x0` base and leaves it alone.
    tex.generate_mipmaps();
    assert_eq!(tex.byte_size(), 32 * 32 * 4);
    // Negative control: a real level 0 keeps its texels when a mip is uploaded above it.
    let mut full = upload_rgba8(32, 32, &[7u8; 32 * 32 * 4]);
    full.upload_2d(
        0,
        1,
        16,
        16,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        None,
        UnpackParams::default(),
    )
    .expect("mip upload");
    assert_eq!(full.base_dims(), (32, 32));
    assert_eq!(full.byte_size(), 32 * 32 * 4 + 16 * 16 * 4);
}

#[test]
pub(super) fn texture_max_level_caps_the_required_mip_chain() {
    let mut tex = gradient(4, 4);
    tex.sampler.mip_filter = MipFilterMode::Linear;
    // A 4x4 base needs levels 0..=2 without a cap.
    assert!(
        !tex.is_complete(true),
        "a missing mip chain must be incomplete"
    );
    tex.generate_mipmaps();
    assert!(tex.is_complete(true));
    assert_eq!(tex.mip_count(), 3);

    // `TEXTURE_MAX_LEVEL` caps the chain at `q`, so the levels below the cap suffice.
    tex.faces[0].truncate(2);
    assert!(!tex.is_complete(true), "q = 2 still needs level 2");
    tex.sampler.max_level = 1;
    assert!(tex.is_complete(true), "q = 1 needs levels 0 and 1 only");
    // Negative control: a cap cannot invent the level it names.
    tex.faces[0].truncate(1);
    assert!(!tex.is_complete(true), "q = 1 still needs level 1");
    tex.sampler.max_level = 0;
    assert!(tex.is_complete(true), "q = 0 needs the base level only");
    // A cap past `p` changes nothing: the chain ends at the 1x1 level.
    tex.sampler.max_level = 1000;
    tex.generate_mipmaps();
    assert!(tex.is_complete(true));
}

#[test]
pub(super) fn immutable_storage_completes_a_short_mip_chain() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.allocate_storage(2, 4, 4, false).expect("storage");
    tex.sampler.mip_filter = MipFilterMode::Linear;
    assert_eq!(tex.mip_count(), 2);
    assert!(
        tex.is_complete(true),
        "texStorage2D(levels = 2) needs levels 0 and 1"
    );

    // Negative control: the same two levels uploaded mutably still need the 1x1 level.
    let mut mutable = Texture::new(TextureTarget::Tex2D);
    for (level, size) in [(0usize, 4u32), (1, 2)] {
        let bytes = vec![0u8; (size * size * 4) as usize];
        mutable
            .upload_2d(
                0,
                level,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("upload");
    }
    mutable.sampler.mip_filter = MipFilterMode::Linear;
    assert!(
        !mutable.is_complete(true),
        "a mutable 4x4 needs level 2 as well"
    );

    // A single immutable level is complete with a mip filter, since `p = 0`.
    let mut one = Texture::new(TextureTarget::Tex2D);
    one.allocate_storage(1, 4, 4, false).expect("storage");
    one.sampler.mip_filter = MipFilterMode::Linear;
    assert!(one.is_complete(true));

    // An immutable cube map needs every face at the levels it allocated.
    let mut cube = Texture::new(TextureTarget::CubeMap);
    cube.allocate_storage(2, 2, 2, false).expect("cube storage");
    cube.sampler.mip_filter = MipFilterMode::Linear;
    assert!(cube.is_complete(true));
    cube.faces[3].truncate(1);
    assert!(
        !cube.is_complete(true),
        "a truncated immutable face is incomplete"
    );
}

#[test]
pub(super) fn is_complete_with_sampler_judges_the_passed_state() {
    let mut tex = gradient(4, 4);
    tex.sampler.mip_filter = MipFilterMode::Linear;
    tex.generate_mipmaps();
    let mip = SamplerState {
        mip_filter: MipFilterMode::Linear,
        ..SamplerState::default()
    };
    let linear = SamplerState {
        mip_filter: MipFilterMode::None,
        ..SamplerState::default()
    };
    assert!(tex.is_complete_with_sampler(&mip, true));
    assert!(tex.is_complete_with_sampler(&linear, true));

    // The texture's own sampler says "no mips"; a mipmapped sampler object must not
    // inherit that answer, and vice versa.
    let single = gradient(4, 4);
    assert!(single.is_complete(true));
    assert!(!single.is_complete_with_sampler(&mip, true));
    assert!(single.is_complete_with_sampler(&linear, true));

    // `base_level` moves both the base image and the required chain.
    let base1 = SamplerState {
        base_level: 1,
        mip_filter: MipFilterMode::Linear,
        ..SamplerState::default()
    };
    assert!(
        tex.is_complete_with_sampler(&base1, true),
        "levels 1 and 2 form the chain"
    );

    // The WebGL 1 NPOT rule reads the passed state too.
    let mut npot = gradient(3, 3);
    npot.sampler.wrap_s = WrapMode::ClampToEdge;
    npot.sampler.wrap_t = WrapMode::ClampToEdge;
    assert!(npot.is_complete(false));
    assert!(!npot.is_complete_with_sampler(&SamplerState::default(), false));
}

#[test]
pub(super) fn is_cube_complete_requires_matching_square_level_zero_faces() {
    let mut cube = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        cube.upload_2d(
            face,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[face as u8; 16]),
            UnpackParams::default(),
        )
        .expect("face");
    }
    assert!(cube.is_cube_complete());

    // A 2D texture is never cube complete, and neither is an empty cube map.
    assert!(!gradient(2, 2).is_cube_complete());
    assert!(!Texture::new(TextureTarget::CubeMap).is_cube_complete());

    // Every face is required.
    let mut missing = Texture::new(TextureTarget::CubeMap);
    for face in 0..5 {
        missing
            .upload_2d(
                face,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8; 16]),
                UnpackParams::default(),
            )
            .expect("face");
    }
    assert!(
        !missing.is_cube_complete(),
        "a missing cube face is not cube complete"
    );

    // Faces must be square and match in dimensions.
    let mut tall = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        tall.upload_2d(
            face,
            0,
            2,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8; 32]),
            UnpackParams::default(),
        )
        .expect("tall face");
    }
    assert!(
        !tall.is_cube_complete(),
        "a non-square face is not cube complete"
    );

    // Faces must also match in format, even at equal dimensions.
    let mut mixed = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        mixed
            .upload_2d(
                face,
                0,
                2,
                2,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&[255u8; 16]),
                UnpackParams::default(),
            )
            .expect("face");
    }
    assert!(mixed.is_cube_complete());
    mixed
        .upload_rgba32f(5, 0, 2, 2, &[0.0; 16])
        .expect("float face");
    assert!(
        !mixed.is_cube_complete(),
        "a float face mixed with U8 is not cube complete"
    );
}

#[test]
pub(super) fn sampler_level_window_and_lod_clamps_select_levels() {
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
    let uv = (Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));

    // `max_level` caps the chain, so a far LOD lands on mip 1.
    let capped = SamplerState {
        max_level: 1,
        ..state
    };
    let out = tex.sample_2d_lod(&capped, uv.0, uv.1, Lane4::splat_f32(4.0));
    assert_texel(lane0(out), [0, 255, 0, 255]);

    // `base_level` moves the mag level to mip 2.
    let high = SamplerState {
        base_level: 2,
        ..state
    };
    let out = tex.sample_2d_lod(&high, uv.0, uv.1, Lane4::zero());
    assert_texel(lane0(out), [0, 0, 255, 255]);

    // `min_lod` forces mip 2 even for a quad that would magnify at LOD 0.
    let forced = SamplerState {
        min_lod: 2.0,
        ..state
    };
    let u = Lane4::from_f32s(0.125, 0.375, 0.125, 0.375);
    let v = Lane4::from_f32s(0.125, 0.125, 0.375, 0.375);
    assert_texel(lane0(tex.sample_2d(&forced, u, v)), [0, 0, 255, 255]);

    // `max_lod` keeps a far LOD on mip 0.
    let near = SamplerState {
        max_lod: 0.0,
        ..state
    };
    let out = tex.sample_2d_lod(&near, uv.0, uv.1, Lane4::splat_f32(3.0));
    assert_texel(lane0(out), [255, 0, 0, 255]);

    // Negative control: the default window still reaches the last level.
    let out = tex.sample_2d_lod(&state, uv.0, uv.1, Lane4::splat_f32(3.0));
    assert_texel(lane0(out), [0, 0, 255, 255]);
}

#[test]
pub(super) fn byte_estimates_match_allocated_storage() {
    assert_eq!(Texture::estimate_upload_bytes(4, 4, false), 64);
    assert_eq!(Texture::estimate_upload_bytes(4, 4, true), 256);
    assert_eq!(Texture::estimate_upload_bytes(0, 4, true), 0);

    let tex = gradient(4, 4);
    assert_eq!(tex.level_bytes(0, 0), 64);
    assert_eq!(tex.level_bytes(0, 1), 0);
    assert_eq!(tex.level_bytes(1, 0), 0);
    assert_eq!(tex.level_is_float(0, 0), Some(false));
    assert_eq!(tex.level_is_float(0, 1), None);
    // The chain below a 4x4 RGBA8 base is 2x2 plus 1x1.
    assert_eq!(tex.estimate_mipmap_delta_bytes(), 16 + 4);

    let mut float = Texture::new(TextureTarget::Tex2D);
    float
        .upload_rgba32f(0, 0, 4, 4, &[0.0; 64])
        .expect("float upload");
    assert_eq!(float.estimate_mipmap_delta_bytes(), 64 + 16);
    assert_eq!(float.level_bytes(0, 0), 256);
    assert_eq!(
        Texture::new(TextureTarget::Tex2D).estimate_mipmap_delta_bytes(),
        0
    );
}

/// The 4-quad POT nearest kernel must match the general nearest sampler bit for bit.
/// A linear POT `SamplerState` with the given wraps and no mip filtering.
pub(super) fn linear_pot_state(wrap_s: WrapMode, wrap_t: WrapMode) -> SamplerState {
    SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s,
        wrap_t,
        ..SamplerState::default()
    }
}

/// A resolved unit must reproduce `sample_2d_16_bound` bit for bit for `REPEAT`,
/// `CLAMP_TO_EDGE` and their cross product, including the inactive-quad contract.
#[test]
pub(super) fn fast_2d_unit_sample_matches_bound_sample() {
    let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
    let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
    let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
    let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
    let actives = [
        Lane16::splat_f32(1.0),
        Lane16::from_array(core::array::from_fn(|i| if i / 4 == 1 { 0.0 } else { 1.0 })),
        Lane16::from_array(core::array::from_fn(|i| {
            if !(4..12).contains(&i) {
                0.0
            } else {
                1.0
            }
        })),
    ];
    for &(w, h) in &[(4u32, 4u32), (8, 2), (2, 8), (16, 16)] {
        let tex = gradient(w, h);
        for &wrap_s in &wraps {
            for &wrap_t in &wraps {
                let state = linear_pot_state(wrap_s, wrap_t);
                let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
                for active in &actives {
                    let mut want = [Lane16::splat_f32(9.0); 4];
                    sample_2d_16_bound(&tex, &state, &u, &v, active, &mut want);
                    let mut got = [Lane16::splat_f32(9.0); 4];
                    unit.sample_into(&u, &v, active, &mut got);
                    for c in 0..4 {
                        for q in 0..4 {
                            assert_eq!(
                                got[c].0[q].to_bits(),
                                want[c].0[q].to_bits(),
                                "{w}x{h} {wrap_s:?} {wrap_t:?} c{c} q{q}"
                            );
                        }
                    }
                }
            }
        }
    }

    // Negative control: `REPEAT` and `CLAMP_TO_EDGE` must still disagree off the edge.
    let tex = gradient(4, 4);
    let out_of_range = (Lane16::splat_f32(1.25), Lane16::splat_f32(0.5));
    let all = Lane16::splat_f32(1.0);
    let mut repeat = [Lane16::zero(); 4];
    let mut clamp = [Lane16::zero(); 4];
    resolve_fast_2d(&tex, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat))
        .expect("repeat unit")
        .sample_into(&out_of_range.0, &out_of_range.1, &all, &mut repeat);
    resolve_fast_2d(
        &tex,
        &linear_pot_state(WrapMode::ClampToEdge, WrapMode::ClampToEdge),
    )
    .expect("clamp unit")
    .sample_into(&out_of_range.0, &out_of_range.1, &all, &mut clamp);
    assert_ne!(
        repeat[0].0[0].to_bits(),
        clamp[0].0[0].to_bits(),
        "the wrap rule must still reach the kernel"
    );
}

/// The integer packed round matches the float pack bit for bit on every bilerp output.
#[test]
pub(super) fn packed_bilerp_round_matches_float_pack_for_all_outputs() {
    let int_pack = |i: i32| -> u8 {
        let t = i + 32768;
        let mut q = t >> 16;
        if (t & 0xffff) == 0xffff && q >= 129 {
            q += 1;
        }
        q as u8
    };
    for i in 0..=255 * 65536 {
        let v = i as f32 * INV_255_65536;
        let want = (v * 255.0 + 0.5) as u8;
        assert_eq!(int_pack(i), want, "fixed-point value {i}");
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        assert_eq!(round_bilerp_channel_i32(i), want, "fixed-point value {i}");
    }
}

/// Packed RGBA8 sampling must match `sample_into` plus `pack_rgba8_quad` bit for bit.
#[test]
pub(super) fn fast_2d_unit_packed_matches_sample_into_and_pack() {
    let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
    let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
    let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
    let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
    for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (8, 2), (2, 8), (16, 16)] {
        let tex = gradient(w, h);
        for &wrap_s in &wraps {
            for &wrap_t in &wraps {
                let state = linear_pot_state(wrap_s, wrap_t);
                let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
                for qm in [0xFu8, 0b0101, 0b1010, 0b0001] {
                    let active = Lane16(core::array::from_fn(|q| {
                        if qm & (1 << q) != 0 {
                            Lane4::all_ones()
                        } else {
                            Lane4::zero()
                        }
                    }));
                    for alpha_byte in [0u8, 0xFF] {
                        let mut sampled = [Lane16::splat_f32(7.0); 4];
                        unit.sample_into(&u, &v, &active, &mut sampled);
                        let mut want = [[0u8; 4]; 16];
                        for q in 0..4 {
                            let [p0, p1, p2, p3] = Lane4::pack_rgba8_quad(
                                sampled[0].0[q],
                                sampled[1].0[q],
                                sampled[2].0[q],
                                sampled[3].0[q],
                            );
                            let base = q * 4;
                            want[base] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
                            want[base + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
                            want[base + 2] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
                            want[base + 3] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
                        }
                        let mut got = [[9u8; 4]; 16];
                        let ok = unit.sample_u8_packed_4quads(&u, &v, qm, alpha_byte, &mut got);
                        assert!(
                            ok,
                            "{w}x{h} {wrap_s:?} {wrap_t:?} qm {qm:#x} alpha {alpha_byte:#x}"
                        );
                        assert_eq!(
                            got, want,
                            "{w}x{h} {wrap_s:?} {wrap_t:?} qm {qm:#x} alpha {alpha_byte:#x}"
                        );
                    }
                }
            }
        }
    }

    // An empty mask leaves `out` untouched, matching `sample_into`'s early return.
    let tex = gradient(4, 4);
    let state = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
    let unit = resolve_fast_2d(&tex, &state).expect("linear POT unit");
    let mut untouched = [[3u8; 4]; 16];
    assert!(unit.sample_u8_packed_4quads(&u, &v, 0, 0xFF, &mut untouched));
    assert_eq!(untouched, [[3u8; 4]; 16]);

    // Negative controls: huge UVs and mirrored wraps decline the packed fast path.
    let huge = (Lane16::splat_f32(1e30), Lane16::splat_f32(0.5));
    let mut out = [[0u8; 4]; 16];
    assert!(!unit.sample_u8_packed_4quads(&huge.0, &huge.1, 0xF, 0, &mut out));
    let mirror = linear_pot_state(WrapMode::MirroredRepeat, WrapMode::Repeat);
    let mirror_unit = resolve_fast_2d(&tex, &mirror).expect("mirror unit");
    assert!(!mirror_unit.sample_u8_packed_4quads(&u, &v, 0xF, 0, &mut out));
}

/// `resolve_fast_2d` accepts exactly the shapes the fixed-point POT kernel handles.
#[test]
pub(super) fn resolve_fast_2d_rejects_non_pot_and_filtered_units() {
    let tex = gradient(8, 8);
    assert!(resolve_fast_2d(&tex, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_some());
    assert!(resolve_fast_2d(
        &tex,
        &linear_pot_state(WrapMode::ClampToEdge, WrapMode::MirroredRepeat)
    )
    .is_some());

    let mut nearest = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
    nearest.min_filter = FilterMode::Nearest;
    nearest.mag_filter = FilterMode::Nearest;
    assert!(
        resolve_fast_2d(&tex, &nearest).is_some(),
        "POT nearest with repeat/clamp uses the cached fast unit"
    );
    nearest.wrap_s = WrapMode::MirroredRepeat;
    assert!(
        resolve_fast_2d(&tex, &nearest).is_none(),
        "mirrored nearest falls back to the general kernel"
    );

    let mut dual = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
    dual.mag_filter = FilterMode::Nearest;
    assert!(
        resolve_fast_2d(&tex, &dual).is_none(),
        "dual filter reads derivatives"
    );

    let mut mips = linear_pot_state(WrapMode::Repeat, WrapMode::Repeat);
    mips.mip_filter = MipFilterMode::Nearest;
    assert!(
        resolve_fast_2d(&two_level_texture(), &mips).is_none(),
        "a two-level chain picks the level per quad"
    );

    let npot = gradient(6, 6);
    assert!(
        resolve_fast_2d(&npot, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_none(),
        "NPOT has no fixed-point POT kernel"
    );

    let mut srgb = upload_rgba8(8, 8, &[128u8; 8 * 8 * 4]);
    srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
    assert!(
        resolve_fast_2d(&srgb, &linear_pot_state(WrapMode::Repeat, WrapMode::Repeat)).is_none(),
        "sRGB keeps the decode path"
    );
}

#[test]
pub(super) fn sample_u8_nearest_pot_4quads_matches_general_nearest() {
    let wraps = [WrapMode::Repeat, WrapMode::ClampToEdge];
    let coords = [-1.5f32, -0.25, 0.0, 0.0625, 0.5, 0.999, 1.0, 1.25, 2.0, 3.5];
    let u = Lane16::from_array(core::array::from_fn(|i| coords[i % coords.len()]));
    let v = Lane16::from_array(core::array::from_fn(|i| coords[(i * 3 + 1) % coords.len()]));
    for &(w, h) in &[(4u32, 4u32), (8, 2), (2, 8), (1, 1)] {
        let (level, _) = paired_levels(w, h);
        let TexelData::U8(bytes) = &level.data else {
            unreachable!("u8 level")
        };
        let pixels = bytes.as_chunks::<4>().0;
        for &wrap_s in &wraps {
            for &wrap_t in &wraps {
                let ws = FastWrap::new(axis_wrap(w, wrap_s)).expect("fast wrap");
                let wt = FastWrap::new(axis_wrap(h, wrap_t)).expect("fast wrap");
                for qm in [0xF, 0b0101, 0b1010] {
                    let mut out = [Lane16::splat_f32(9.0); 4];
                    sample_u8_nearest_pot_4quads(pixels, w, h, ws, wt, &u, &v, qm, &mut out);
                    for q in 0..4 {
                        if qm & (1 << q) == 0 {
                            assert_eq!(out[0].0[q].to_f32s(), [9.0; 4], "quad {q} untouched");
                            continue;
                        }
                        let want = sample_u8_nearest_quad(
                            pixels,
                            w as usize,
                            ws.axis(),
                            wt.axis(),
                            u.0[q].to_f32s(),
                            v.0[q].to_f32s(),
                            w,
                            h,
                        );
                        for c in 0..4 {
                            assert_eq!(
                                out[c].0[q].to_bits(),
                                want[c].to_bits(),
                                "{w}x{h} {wrap_s:?} {wrap_t:?} q{q} c{c}"
                            );
                        }
                    }
                }
            }
        }
    }

    // Negative control: repeat and clamp must disagree outside `[0, 1)`.
    let (level, _) = paired_levels(4, 4);
    let TexelData::U8(bytes) = &level.data else {
        unreachable!("u8 level")
    };
    let pixels = bytes.as_chunks::<4>().0;
    let u = Lane16::splat_f32(1.25);
    let v = Lane16::splat_f32(0.5);
    let mut repeat = [Lane16::zero(); 4];
    let mut clamp = [Lane16::zero(); 4];
    sample_u8_nearest_pot_4quads(
        pixels,
        4,
        4,
        FastWrap::PotRepeat(3),
        FastWrap::PotRepeat(3),
        &u,
        &v,
        0xF,
        &mut repeat,
    );
    sample_u8_nearest_pot_4quads(
        pixels,
        4,
        4,
        FastWrap::Clamp(3),
        FastWrap::Clamp(3),
        &u,
        &v,
        0xF,
        &mut clamp,
    );
    assert_ne!(
        repeat[0].0[0].to_f32s()[0].to_bits(),
        clamp[0].0[0].to_f32s()[0].to_bits(),
        "repeat and clamp must select different texels"
    );
}

/// The 16-wide nearest dispatch must equal per-quad `sample_2d` for POT textures.
#[test]
pub(super) fn nearest_pot_batch_matches_per_quad_sample_2d() {
    let tex = gradient(8, 8);
    let u = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 7.0) * 0.17));
    let v = Lane16::from_array(core::array::from_fn(|i| (i as f32 - 3.0) * 0.11));
    let active = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(11.0));
    for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
        let state = nearest_state(wrap);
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
                    "{wrap:?} q{q} c{c}"
                );
            }
        }
    }
}

/// Uploads one POT U8 2D texture with the `sizes` mip chain, largest first.
pub(super) fn upload_u8_chain(sizes: &[u32]) -> Texture {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    for (level, &size) in sizes.iter().enumerate() {
        let (data, _) = paired_levels(size, size);
        let TexelData::U8(bytes) = data.data else {
            unreachable!("paired_levels is u8")
        };
        tex.upload_2d(
            0,
            level,
            size,
            size,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("mip level");
    }
    tex
}

/// Packs one 4-lane value per batch slot, so each slot is its own quad.
pub(super) fn lanes16(quads: &[[f32; 4]]) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::from_f32s(quads[q][0], quads[q][1], quads[q][2], quads[q][3])
    }))
}

/// Packs one 4-lane integer quad per batch slot as raw 32-bit integer lane bits.
pub(super) fn lanes16_i32(quads: &[[i32; 4]]) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::from_bits([
            quads[q][0] as u32,
            quads[q][1] as u32,
            quads[q][2] as u32,
            quads[q][3] as u32,
        ])
    }))
}

/// Compares one 16-wide batch with the per-quad 4-wide sampler, bit for bit.
pub(super) fn assert_batch_matches_quads(
    batch: &[Lane16; 4],
    active: &Lane16,
    expected: impl Fn(usize) -> [Lane4; 4],
    case: &str,
) {
    for q in 0..4 {
        let want = if active.0[q].any_true() {
            expected(q)
        } else {
            [Lane4::zero(); 4]
        };
        for c in 0..4 {
            assert_eq!(
                batch[c].0[q].to_bits(),
                want[c].to_bits(),
                "{case} q{q} c{c}: {} vs {}",
                batch[c].0[q].to_f32s()[0],
                want[c].to_f32s()[0],
            );
        }
    }
}

/// `rho_sq <= 1` skips the mip selection exactly; anything above it must still blend.
#[test]
pub(super) fn magnified_rho_bypass_is_exact_and_keeps_mip_negative_controls() {
    let tex = upload_u8_chain(&[8, 4, 2]);
    let active = Lane16::all_ones();
    // One texel of step on the 8-texel axis is `rho_sq == 1.0` exactly.
    let quads: [(&str, [f32; 4], [f32; 4]); 5] = [
        ("rho_sq == 0", [0.25; 4], [0.25; 4]),
        ("rho_sq == 1", [0.25, 0.375, 0.25, 0.375], [0.25; 4]),
        ("rho_sq < 1", [0.25, 0.3749, 0.25, 0.3749], [0.25; 4]),
        ("rho_sq > 1", [0.25, 0.3751, 0.25, 0.3751], [0.25; 4]),
        ("NaN uv", [f32::NAN; 4], [0.25; 4]),
    ];
    for (name, us, vs) in quads {
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
        let rho = quad_rho_sq(u, v, 8, 8);
        match name {
            "rho_sq == 0" => assert_eq!(rho, 0.0, "{name}"),
            "rho_sq == 1" => assert_eq!(rho, 1.0, "{name}"),
            "rho_sq < 1" => assert!(rho < 1.0, "{name}: {rho}"),
            "rho_sq > 1" => assert!(rho > 1.0 && rho < 2.0, "{name}: {rho}"),
            _ => assert!(rho.is_nan(), "{name}: {rho}"),
        }
    }
    let filters = [
        (
            FilterMode::Linear,
            FilterMode::Linear,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Nearest,
            FilterMode::Nearest,
            MipFilterMode::Nearest,
        ),
        (
            FilterMode::Nearest,
            FilterMode::Linear,
            MipFilterMode::Linear,
        ),
        (
            FilterMode::Linear,
            FilterMode::Nearest,
            MipFilterMode::Linear,
        ),
    ];
    // `min_lod > 0` lifts a magnified quad off level 0, so the bypass must not fire.
    for min_lod in [-1000.0f32, -2.0, 0.0, 0.5] {
        for &(min_filter, mag_filter, mip_filter) in &filters {
            let state = SamplerState {
                min_filter,
                mag_filter,
                mip_filter,
                min_lod,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for (name, us, vs) in quads {
                let u = lanes16(&[us; 4]);
                let v = lanes16(&[vs; 4]);
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                assert_batch_matches_quads(
                    &batch,
                    &active,
                    |q| bound.sample_2d(0, u.0[q], v.0[q]),
                    &format!("{state:?} {name}"),
                );
            }
        }
    }
    // The bypass result is the explicit level-0 sample, and the `min_lod` control is not.
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let u = Lane4::from_f32s(0.25, 0.375, 0.25, 0.375);
    let v = Lane4::splat_f32(0.25);
    let level0 = tex.sample_2d_lod(&state, u, v, Lane4::zero());
    let bypass = tex.sample_2d(&state, u, v);
    for c in 0..4 {
        assert_eq!(bypass[c].to_bits(), level0[c].to_bits(), "channel {c}");
    }
    let lifted = tex.sample_2d(
        &SamplerState {
            min_lod: 0.5,
            ..state
        },
        u,
        v,
    );
    let blends = (0..4).any(|c| lifted[c].to_bits() != level0[c].to_bits());
    assert!(
        blends,
        "min_lod = 0.5 must blend mip 1 in, not reuse level 0"
    );
    // One ulp of step above the boundary must take the mip path as well.
    let above = Lane4::from_f32s(0.25, 0.3751, 0.25, 0.3751);
    let mip = tex.sample_2d(&state, above, v);
    let mip_level0 = tex.sample_2d_lod(&state, above, v, Lane4::zero());
    assert!(
        (0..4).any(|c| mip[c].to_bits() != mip_level0[c].to_bits()),
        "rho_sq = 1.0 + ulp must blend mip 1"
    );
}

/// Quads that share both mip levels blend in one 16-wide pass, exactly as per quad.
#[test]
pub(super) fn trilinear_quad_batch_matches_per_quad_and_handles_mixed_levels() {
    let tex = upload_u8_chain(&[16, 8, 4, 2]);
    let active = Lane16::all_ones();
    // One 2x2 quad per slot: u steps by `step` texels, v is constant, so `rho_sq` is
    // `step^2` and the quad LOD is `log2(step)`. The first three share levels 0/1.
    let quads = |steps: [f32; 4]| {
        let mut us = [[0.0f32; 4]; 4];
        let mut vs = [[0.375f32; 4]; 4];
        for q in 0..4 {
            let s = steps[q] / 16.0;
            us[q] = [0.25, 0.25 + s, 0.25, 0.25 + s];
            vs[q] = [0.375; 4];
        }
        (lanes16(&us), lanes16(&vs))
    };
    for steps in [[1.1f32, 1.4, 1.7, 1.9], [1.1, 1.4, 1.7, 2.5]] {
        let (u, v) = quads(steps);
        let lods: [f32; 4] = core::array::from_fn(|q| quad_lod_uniform(u.0[q], v.0[q], 16, 16));
        let levels: [(usize, usize); 4] = core::array::from_fn(|q| {
            let (lo, hi, _) = mip_levels(lods[q], MipFilterMode::Linear, 3);
            (lo, hi)
        });
        if steps[3] < 2.0 {
            assert!(
                levels.iter().all(|&(lo, hi)| lo == 0 && hi == 1),
                "{levels:?}"
            );
            assert!(lods[0] != lods[1] && lods[1] != lods[2], "{lods:?}");
        } else {
            assert_eq!(levels[3], (1, 2), "the last quad must leave levels 0/1");
        }
        for &(min_filter, mag_filter, mip_filter) in &[
            (
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Nearest,
                FilterMode::Nearest,
                MipFilterMode::Linear,
            ),
            (
                FilterMode::Linear,
                FilterMode::Linear,
                MipFilterMode::Nearest,
            ),
        ] {
            let state = SamplerState {
                min_filter,
                mag_filter,
                mip_filter,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_16(0, &u, &v, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d(0, u.0[q], v.0[q]),
                &format!("{state:?} {steps:?}"),
            );
        }
    }
    // Negative control: the blend must not be a level-0 sample.
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
        ..SamplerState::default()
    };
    let (u, v) = quads([1.1, 1.4, 1.7, 1.9]);
    let blended = tex.sample_2d(&state, u.0[1], v.0[1]);
    let level0 = tex.sample_2d_lod(&state, u.0[1], v.0[1], Lane4::zero());
    assert!(
        (0..4).any(|c| blended[c].to_bits() != level0[c].to_bits()),
        "the trilinear batch must blend mip 1 in"
    );
}

/// Explicit-LOD batches take the 16-wide path for uniform levels only.
#[test]
pub(super) fn sample_2d_lod_16_batches_uniform_levels_and_keeps_per_lane_lods() {
    let tex = upload_u8_chain(&[8, 4, 2]);
    let active = Lane16::all_ones();
    let us = [0.13f32, 0.37, 0.61, 0.89];
    let vs = [0.21f32, 0.43, 0.67, 0.93];
    let u = lanes16(&[[us[0]; 4], [us[1]; 4], [us[2]; 4], [us[3]; 4]]);
    let v = lanes16(&[[vs[0]; 4], [vs[1]; 4], [vs[2]; 4], [vs[3]; 4]]);
    let per_quad = [
        Lane4::from_f32s(0.2, 0.2, 0.2, 0.2),
        Lane4::from_f32s(0.4, 0.4, 0.4, 0.4),
        Lane4::from_f32s(0.6, 0.6, 0.6, 0.6),
        Lane4::from_f32s(0.8, 0.8, 0.8, 0.8),
    ];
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
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
    ];
    let cases: [(&str, Lane16); 4] = [
        ("uniform level", Lane16([Lane4::splat_f32(0.25); 4])),
        (
            "per-lane fractions",
            Lane16([Lane4::from_f32s(0.2, 0.8, 0.2, 0.8); 4]),
        ),
        ("per-quad levels", Lane16(per_quad)),
        (
            "straddling and mixed",
            Lane16([
                Lane4::from_f32s(0.9, 1.1, 0.9, 1.1),
                Lane4::from_f32s(-0.5, 0.5, -0.5, 0.5),
                Lane4::zero(),
                Lane4::from_f32s(f32::NAN, f32::NAN, f32::NAN, f32::NAN),
            ]),
        ),
    ];
    for state in states {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        for (name, lod) in cases {
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                &format!("{state:?} {name}"),
            );
        }
    }
    // Negative control: a uniform 0.5 blend is not the level-0 sample.
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..SamplerState::default()
    };
    let half = tex.sample_2d_lod(&state, u.0[0], v.0[0], Lane4::splat_f32(0.5));
    let level0 = tex.sample_2d_lod(&state, u.0[0], v.0[0], Lane4::zero());
    assert!(
        (0..4).any(|c| half[c].to_bits() != level0[c].to_bits()),
        "lod = 0.5 must blend mip 1 in"
    );
}

/// The 4-lane face projection must match `cube_face` lane for lane, bits included.
#[test]
pub(super) fn cube_face_quad_matches_the_scalar_projection() {
    let dirs: [[f32; 3]; 24] = [
        [1.0, 0.2, 0.1],
        [-1.0, 0.2, 0.1],
        [0.2, 1.0, 0.1],
        [0.2, -1.0, 0.1],
        [0.1, 0.2, 1.0],
        [0.1, 0.2, -1.0],
        // Ties resolve to the earlier axis, as the scalar table does.
        [1.0, 1.0, 0.5],
        [1.0, 0.5, 1.0],
        [0.5, 1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, -1.0, -0.5],
        // Degenerate, non-finite and subnormal directions take the face centre.
        [0.0, 0.0, 0.0],
        [-0.0, -0.0, -0.0],
        [f32::INFINITY, 1.0, 0.0],
        [f32::NEG_INFINITY, 1.0, 0.0],
        [f32::NAN, 0.0, 1.0],
        [f32::NAN, f32::NAN, f32::NAN],
        [1e-30, 0.0, 0.0],
        [1e-30, -1e-30, 1e-30],
        [f32::MAX, 1.0, 1.0],
        [-f32::MAX, 1.0, 1.0],
        [3.5, -2.25, 0.75],
        [-0.125, 4.0, -9.5],
        [0.5, 0.5, -0.5],
    ];
    for chunk in dirs.chunks(4) {
        let x = Lane4::from_f32s(chunk[0][0], chunk[1][0], chunk[2][0], chunk[3][0]);
        let y = Lane4::from_f32s(chunk[0][1], chunk[1][1], chunk[2][1], chunk[3][1]);
        let z = Lane4::from_f32s(chunk[0][2], chunk[1][2], chunk[2][2], chunk[3][2]);
        let (face, s, t) = cube_face_quad(x, y, z);
        let (faces, ss, ts) = (face.to_f32s(), s.to_f32s(), t.to_f32s());
        for i in 0..4 {
            let d = chunk[i];
            let (want_face, want_s, want_t) = cube_face(d[0], d[1], d[2]);
            assert_eq!(faces[i] as usize, want_face, "{d:?} face");
            // A NaN result has no defined payload, so only its NaN-ness is compared.
            assert!(
                (ss[i].is_nan() && want_s.is_nan()) || ss[i].to_bits() == want_s.to_bits(),
                "{d:?} s: {} vs {want_s}",
                ss[i]
            );
            assert!(
                (ts[i].is_nan() && want_t.is_nan()) || ts[i].to_bits() == want_t.to_bits(),
                "{d:?} t: {} vs {want_t}",
                ts[i]
            );
        }
    }
}
