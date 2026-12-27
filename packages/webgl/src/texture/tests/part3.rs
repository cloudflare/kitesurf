// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Cube batches stay bit-exact for same-face, cross-face and trilinear quads.
#[test]
pub(super) fn sample_cube_16_mipmapped_and_cross_face_is_bit_exact() {
    let tex = mipmapped_cube(8);
    let mut quads = Vec::new();
    for face in 0..6 {
        quads.push(face_quad(face, -0.45, -0.35, 0.5, 0.45));
    }
    // A quad across the +X/+Y seam, and one near the +Z face centre.
    quads.push(([1.0, 0.2, 1.0, 0.3], [0.2, 1.0, 0.3, 1.0], [0.1; 4]));
    quads.push(([0.0, 0.1, -0.1, 0.2], [0.0, 0.0, 0.1, 0.1], [1.0; 4]));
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
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Nearest,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::MirroredRepeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            mag_filter: FilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
    ];
    for state in states {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        for batch in quads.chunks(4) {
            let xs: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].0);
            let ys: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].1);
            let zs: [[f32; 4]; 4] = core::array::from_fn(|i| batch[i].2);
            let (xs, ys, zs) = (lanes16(&xs), lanes16(&ys), lanes16(&zs));
            let active = Lane16::all_ones();
            let mut out = [Lane16::zero(); 4];
            bound.sample_cube_16(0, &xs, &ys, &zs, &active, &mut out);
            assert_batch_matches_quads(
                &out,
                &active,
                |q| bound.sample_cube(0, xs.0[q], ys.0[q], zs.0[q]),
                &format!("{state:?} batch {batch:?}"),
            );
        }
        // Small-step same-face quads are within one U8 step of the scalar reference.
        for face in 0..6 {
            let (xs, ys, zs) = face_quad(face, -0.3, -0.2, 0.4, 0.4);
            let (xq, yq, zq) = (lanes16(&[xs; 4]), lanes16(&[ys; 4]), lanes16(&[zs; 4]));
            let active = Lane16::all_ones();
            let mut out = [Lane16::zero(); 4];
            bound.sample_cube_16(0, &xq, &yq, &zq, &active, &mut out);
            for q in 0..4 {
                let want = cube_explicit_lod(&tex, &state, xs, ys, zs);
                for c in 0..4 {
                    assert_close(
                        out[c].0[q].to_f32s()[0],
                        want[c].to_f32s()[0],
                        FIXED_STEP,
                        &format!("{state:?} face {face} q{q} c{c}"),
                    );
                }
            }
        }
    }
}

/// Mirrored repeat taps must match the scalar `wrap_coord` at every boundary, POT and NPOT.
#[test]
pub(super) fn mirrored_repeat_pot_and_npot_match_the_scalar_reference() {
    let us = [
        -1.25f32, -1.0, -0.5, -0.01, 0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5,
    ];
    for (w, h) in [(8, 8), (6, 6)] {
        let tex = gradient(w, h);
        let level = &tex.faces[0][0];
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::MirroredRepeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let tol = if filter == FilterMode::Nearest {
                0.0
            } else {
                FIXED_STEP
            };
            for chunk in us.chunks(4) {
                let mut quads = [[0.0f32; 4]; 4];
                for (q, &u) in chunk.iter().enumerate() {
                    quads[q] = [u; 4];
                }
                let u = lanes16(&quads);
                let v = lanes16(&[[0.3f32; 4]; 4]);
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &Lane16::all_ones(), &mut batch);
                for (q, &u0) in chunk.iter().enumerate() {
                    let want = sample_level(level, u0, 0.3, filter, state.wrap_s, state.wrap_t);
                    for c in 0..4 {
                        assert_close(
                            batch[c].0[q].to_f32s()[0],
                            want[c],
                            tol,
                            &format!("{w}x{h} {filter:?} u={u0} q{q} c{c}"),
                        );
                    }
                }
            }
        }
    }
    // Exact nearest parity for the GLES `mirror(i)` table on a 4-texel axis.
    let tex = gradient(4, 4);
    let state = nearest_state(WrapMode::MirroredRepeat);
    for (u, red) in [
        (-1.25, 192u32),
        (-1.0, 192),
        (-0.5, 64),
        (-0.01, 0),
        (0.0, 0),
        (1.0, 192),
        (1.5, 64),
        (2.0, 0),
        (2.5, 128),
    ] {
        assert_eq!(red_u8(sample(&tex, &state, u, 0.1)), red, "u = {u}");
    }
}

/// Uniform `lod <= 0` batches bypass level selection; varying LODs keep the per-lane path.
#[test]
pub(super) fn magnified_lod_batch_bypasses_level_select_and_keeps_varying_lods() {
    let tex = upload_u8_chain(&[8, 4, 2]);
    let active = Lane16::all_ones();
    let us = [[0.13f32; 4], [0.37; 4], [0.61; 4], [0.89; 4]];
    let vs = [[0.21f32; 4], [0.43; 4], [0.67; 4], [0.93; 4]];
    let u = lanes16(&us);
    let v = lanes16(&vs);
    let states = [
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Nearest,
            wrap_s: WrapMode::MirroredRepeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
    ];
    for state in states {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        for lod_value in [-2.0f32, -0.5, 0.0] {
            let lod = Lane16([Lane4::splat_f32(lod_value); 4]);
            assert!(lod_le_zero(&lod, 0xF), "lod {lod_value}");
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
                &format!("{state:?} lod {lod_value}"),
            );
        }
        let integer = Lane16([Lane4::splat_f32(1.0); 4]);
        assert_eq!(uniform_integer_lod(&integer, 0xF, &state, 2), Some(1));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_lod_16(0, &u, &v, &integer, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| bound.sample_2d_lod(0, u.0[q], v.0[q], integer.0[q]),
            &format!("{state:?} integer lod"),
        );
        let level0 = bound.sample_2d_lod(0, u.0[0], v.0[0], Lane4::zero());
        assert!(
            (0..4).any(|c| batch[c].0[0].to_bits() != level0[c].to_bits()),
            "a uniform integer LOD must not reuse level 0"
        );
        // Negative controls: straddling and per-lane LODs must take the per-lane path.
        let varying = Lane16([
            Lane4::from_f32s(0.4, 0.9, 1.2, 1.6),
            Lane4::from_f32s(-0.5, 0.5, -0.5, 0.5),
            Lane4::from_f32s(1.0, 1.0, 1.0, 1.0),
            Lane4::from_f32s(f32::NAN, 2.0, 0.0, 1.5),
        ]);
        assert!(!lod_le_zero(&varying, 0xF));
        assert_eq!(uniform_integer_lod(&varying, 0xF, &state, 2), None);
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_lod_16(0, &u, &v, &varying, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| bound.sample_2d_lod(0, u.0[q], v.0[q], varying.0[q]),
            &format!("{state:?} varying lods"),
        );
    }
    // `min_lod > 0` lifts the LOD off level 0, so the magnification bypass must not fire.
    let lifted = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        min_lod: 0.5,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, lifted));
    let lod = Lane16([Lane4::splat_f32(-2.0); 4]);
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
        "min_lod lifted",
    );
    let level0 = sample_level(
        &tex.faces[0][0],
        u.0[0].to_f32s()[0],
        v.0[0].to_f32s()[0],
        FilterMode::Linear,
        lifted.wrap_s,
        lifted.wrap_t,
    );
    assert!(
        (0..4).any(|c| batch[c].0[0].to_f32s()[0] != level0[c]),
        "min_lod = 0.5 must blend mip 1 in"
    );
}

/// Divergent mip quads that share a level pair group together and stay per-quad exact.
#[test]
pub(super) fn divergent_mip_quads_group_shared_levels_and_match_per_quad() {
    let tex = upload_u8_chain(&[16, 8, 4, 2]);
    let active = Lane16::all_ones();
    // `step` texels of u derivative on the 16-texel base gives quad LOD `log2(step)`.
    let steps = [1.1f32, 1.4, 2.5, 2.8];
    let mut us = [[0.0f32; 4]; 4];
    for q in 0..4 {
        let s = steps[q] / 16.0;
        us[q] = [0.25, 0.25 + s, 0.25, 0.25 + s];
    }
    let u = lanes16(&us);
    let v = lanes16(&[[0.375f32; 4]; 4]);
    let states = [
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        },
    ];
    for state in states {
        let levels: [(usize, usize); 4] = core::array::from_fn(|q| {
            let lod = state.clamp_lod(quad_lod_uniform(u.0[q], v.0[q], 16, 16));
            let (lo, hi, _) = mip_levels(lod, state.mip_filter, 3);
            (lo, hi)
        });
        // Negative control: the batch really is divergent, in two pairs.
        assert_eq!(levels[0], levels[1], "{levels:?}");
        assert_eq!(levels[2], levels[3], "{levels:?}");
        assert_ne!(levels[0], levels[2], "{levels:?}");
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| bound.sample_2d(0, u.0[q], v.0[q]),
            &format!("{state:?} {levels:?}"),
        );
    }
}

/// Batched texel fetches hoist level 0, zero out-of-range texels, and honour the mask.
#[test]
pub(super) fn texel_fetch_2d_16_batches_in_bounds_and_zeroes_out_of_bounds() {
    let tex = gradient(8, 8);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, SamplerState::default()));
    let xs = [[-1, 0, 3, 7], [1, 7, 8, 2], [0, 4, 6, 1], [3, 5, 7, 9]];
    let ys = [[0, 2, 8, 7], [1, 3, 0, 5], [0, 7, 7, 1], [2, 4, 6, 8]];
    let x = lanes16_i32(&xs);
    let y = lanes16_i32(&ys);
    let active = Lane16::all_ones();
    let mut out = [Lane16::zero(); 4];
    bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
    for q in 0..4 {
        for l in 0..4 {
            let (ix, iy) = (xs[q][l], ys[q][l]);
            let in_bounds = (0..8).contains(&ix) && (0..8).contains(&iy);
            let want = if in_bounds {
                let x4 = Lane4::splat_i32(ix);
                let y4 = Lane4::splat_i32(iy);
                tex.texel_fetch_2d(x4, y4, Lane4::zero())[0].to_f32s()[0]
            } else {
                0.0
            };
            assert_eq!(out[0].0[q].to_f32s()[l], want, "q{q} l{l} ({ix}, {iy})");
        }
    }
    // The out-of-range lane is `[0, 0, 0, 0]`, not the clamped edge texel.
    let out_of_range = tex.texel_fetch_2d(Lane4::splat_i32(-1), Lane4::splat_i32(8), Lane4::zero());
    assert_eq!(out[1].0[0].to_f32s()[0], 0.0);
    for channel in out_of_range {
        assert_eq!(
            channel.to_f32s(),
            [0.0; 4],
            "out-of-range texelFetch is zero"
        );
    }
    // Partial mask: inactive quads are cleared even when `out` arrives dirty.
    let mut out = [Lane16::splat_f32(7.0); 4];
    let active = Lane16::from_array(core::array::from_fn(|i| {
        if i < 4 || (8..12).contains(&i) {
            1.0
        } else {
            0.0
        }
    }))
    .gt(Lane16::zero());
    bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
    for q in [1usize, 3] {
        for (c, channel) in out.iter().enumerate() {
            assert_eq!(channel.0[q].to_f32s(), [0.0; 4], "inactive q{q} c{c}");
        }
    }
    assert_eq!(out[0].0[0].to_f32s()[0], 0.0);
    // Varying LOD keeps the per-lane fetch, which zeroes out-of-range texels too.
    let chain = upload_u8_chain(&[8, 4, 2]);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &chain, SamplerState::default()));
    let lod = lanes16_i32(&[[0, 1, 2, 0]; 4]);
    let xs = [[0, 1, 1, 7]; 4];
    let ys = [[0, 1, 0, 7]; 4];
    let (x, y) = (lanes16_i32(&xs), lanes16_i32(&ys));
    let mut out = [Lane16::zero(); 4];
    bound.texel_fetch_2d_16(0, &x, &y, &lod, &Lane16::all_ones(), &mut out);
    for q in 0..4 {
        let want = chain.texel_fetch_2d(x.0[q], y.0[q], lod.0[q]);
        for c in 0..4 {
            assert_eq!(
                out[c].0[q].to_bits(),
                want[c].to_bits(),
                "varying lod q{q} c{c}"
            );
        }
    }
    // A varying LOD that lands out of range on its level is `[0, 0, 0, 0]` as well.
    let lod2 = lanes16_i32(&[[2; 4]; 4]);
    let xo = lanes16_i32(&[[0, 5, 1, 2]; 4]);
    let yo = lanes16_i32(&[[0; 4]; 4]);
    let mut out = [Lane16::splat_f32(7.0); 4];
    bound.texel_fetch_2d_16(0, &xo, &yo, &lod2, &Lane16::all_ones(), &mut out);
    assert_eq!(
        out[0].0[0].to_f32s()[1],
        0.0,
        "lod 2, x = 5 is out of range"
    );
    assert_ne!(out[0].0[0].to_f32s()[2], 0.0, "lod 2, x = 1 is in range");
    // An unbound slot keeps the opaque-black default for active quads.
    let empty = BoundSamplers::new();
    let mut out = [Lane16::zero(); 4];
    empty.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
    assert_eq!(out[3].0[0].to_f32s(), [1.0; 4]);
    // `texelFetch` indexes stored levels directly; `base_level` must not shift it.
    let mut bound = BoundSamplers::new();
    let shifted = SamplerState {
        base_level: 1,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &chain, shifted));
    let mut out = [Lane16::zero(); 4];
    bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
    let want = chain.texel_fetch_2d(x.0[0], y.0[0], Lane4::zero());
    for (c, channel) in want.iter().enumerate() {
        assert_eq!(out[c].0[0].to_bits(), channel.to_bits(), "base_level c{c}");
    }
}

/// RGBA32F and depth32F single levels take the SIMD kernel, bit-identical to the scalar path.
#[test]
pub(super) fn rgba32f_and_depth32f_single_levels_match_the_scalar_reference() {
    let mut rgba = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut rgba, 8, 8);
    let mut depth = Texture::new(TextureTarget::Tex2D);
    let depths: Vec<f32> = (0..64).map(|i| (i as f32) * (1.0 / 64.0)).collect();
    depth
        .upload_depth_f32(0, 0, 8, 8, &depths)
        .expect("depth level");
    let us = [[0.13f32; 4], [0.37; 4], [0.61; 4], [0.89; 4]];
    let vs = [[0.21f32; 4], [0.43; 4], [0.67; 4], [0.93; 4]];
    let u = lanes16(&us);
    let v = lanes16(&vs);
    let active = Lane16::all_ones();
    let lod = Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 - 1.0));
    for tex in [&rgba, &depth] {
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
                assert!(bound.bind(0, tex, state));
                let mut batch = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                let mut lod_batch = [Lane16::zero(); 4];
                bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut lod_batch);
                let level = &tex.faces[0][0];
                // A mirrored axis flips in float space, so it gets a 1e-5 tolerance.
                let tol = if wrap == WrapMode::MirroredRepeat {
                    1e-5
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
                                &format!("{filter:?} {wrap:?} q{q} l{l} c{c}"),
                            );
                            assert_close(
                                lod_batch[c].0[q].to_f32s()[l],
                                value,
                                tol,
                                &format!("lod {filter:?} {wrap:?} q{q} l{l} c{c}"),
                            );
                        }
                    }
                }
            }
        }
    }
    // Negative control: the float path keeps raw values, not U8-quantized ones.
    let state = SamplerState::default();
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &rgba, state));
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
    let raw = batch[0].0[0].to_f32s()[0];
    assert!(
        (raw * 255.0).fract() > 1e-3,
        "float sample {raw} was quantized"
    );
}

/// Depth32F, R32F and RGBA32F single levels stay bit-exact to the scalar sampler for both
/// filters and wraps on POT and NPOT sizes, through both 16-lane entry points.
#[test]
pub(super) fn depth_and_float_4quad_fast_paths_match_scalar_pot_npot() {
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
    let active = Lane16::all_ones();
    let lod = Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 - 1.0));
    for (w, h) in [(8u32, 8u32), (5, 3), (7, 2)] {
        let texels = (w * h) as usize;
        let mut depth = Texture::new(TextureTarget::Tex2D);
        let depths: Vec<f32> = (0..texels)
            .map(|i| (i as f32 + 0.25) / texels as f32)
            .collect();
        depth
            .upload_depth_f32(0, 0, w, h, &depths)
            .expect("depth level");

        let mut r32f = Texture::new(TextureTarget::Tex2D);
        let mut red_bytes = Vec::with_capacity(texels * 4);
        for i in 0..texels {
            red_bytes.extend_from_slice(&((i as f32 + 0.5) * 0.03125).to_le_bytes());
        }
        r32f.upload_2d_src(
            0,
            0,
            w,
            h,
            TexFormat::Rgba32F,
            0x1903,
            TexDataType::Float,
            Some(&red_bytes),
            UnpackParams::default(),
        )
        .expect("r32f level");

        let mut rgba = Texture::new(TextureTarget::Tex2D);
        push_float_level(&mut rgba, w, h);

        for tex in [&depth, &r32f, &rgba] {
            for filter in [FilterMode::Nearest, FilterMode::Linear] {
                for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter: MipFilterMode::None,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, tex, state));
                    let mut batch = [Lane16::zero(); 4];
                    let mut lod_batch = [Lane16::zero(); 4];
                    bound.sample_2d_16(0, &u, &v, &active, &mut batch);
                    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut lod_batch);
                    let level = &tex.faces[0][0];
                    for q in 0..4 {
                        for l in 0..4 {
                            let want = sample_level(level, us[q][l], vs[q][l], filter, wrap, wrap);
                            for (c, &value) in want.iter().enumerate() {
                                let case = format!("{w}x{h} {filter:?} {wrap:?} q{q} l{l} c{c}");
                                let tol = if filter == FilterMode::Linear {
                                    1e-6
                                } else {
                                    0.0
                                };
                                assert_close(
                                    batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!("sample_2d_16 {case}"),
                                );
                                assert_close(
                                    lod_batch[c].0[q].to_f32s()[l],
                                    value,
                                    tol,
                                    &format!("sample_2d_lod_16 {case}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Row-major reference for `masked_taps`: the same four texels, addressed without the
/// POT shift/mask, so the bit tricks are proven equal to plain `y * w + x` indexing.
pub(super) fn masked_taps_row_major(
    pixels: &[[u8; 4]],
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let (x0, x1) = (tap_array(x.0), tap_array(x.1));
    let (y0, y1) = (tap_array(y.0), tap_array(y.1));
    let texel = |index: usize| u32::from_le_bytes(pixels.get(index).copied().unwrap_or([0; 4]));
    let mut p = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
    for l in 0..4 {
        let r0 = y0[l] * w;
        let r1 = y1[l] * w;
        p.0[l] = texel(r0 + x0[l]);
        p.1[l] = texel(r0 + x1[l]);
        p.2[l] = texel(r1 + x0[l]);
        p.3[l] = texel(r1 + x1[l]);
    }
    p
}

/// The masked POT gather must return the same words as row-major indexing.
#[test]
pub(super) fn masked_pot_gathers_match_row_major_indexing_across_wraps() {
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for &(w, h) in &[(1u32, 1u32), (2, 2), (4, 4), (256, 256)] {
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
                let Some(ws) = FastWrap::new(axis_wrap(w, wrap_s)) else {
                    continue;
                };
                let Some(wt) = FastWrap::new(axis_wrap(h, wrap_t)) else {
                    continue;
                };
                let (Some(x), Some(y)) = (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) else {
                    continue;
                };
                let masked = masked_taps(pixels, w.trailing_zeros(), x, y);
                let row_major = masked_taps_row_major(pixels, w as usize, x, y);
                assert_eq!(masked, row_major, "{w}x{h} {wrap_s:?} {wrap_t:?}");
            }
        }
    }
}

#[test]
pub(super) fn red_and_r32f_uploads_expand_alpha_to_one() {
    let mut red = Texture::new(TextureTarget::Tex2D);
    red.upload_2d_src(
        0,
        0,
        2,
        1,
        TexFormat::R8,
        0x1903,
        TexDataType::UnsignedByte,
        Some(&[128, 64]),
        UnpackParams::default(),
    )
    .expect("RED upload");
    let (_, _, bytes) = red.copy_rgba8(0, 0).expect("level 0");
    assert_eq!(bytes, vec![128, 0, 0, 255, 64, 0, 0, 255]);

    let mut rg = Texture::new(TextureTarget::Tex2D);
    rg.upload_2d_src(
        0,
        0,
        1,
        1,
        TexFormat::Rg8,
        0x8227,
        TexDataType::UnsignedByte,
        Some(&[10, 20]),
        UnpackParams::default(),
    )
    .expect("RG upload");
    assert_eq!(
        rg.copy_rgba8(0, 0).expect("level 0").2,
        vec![10, 20, 0, 255]
    );

    let mut r32f = Texture::new(TextureTarget::Tex2D);
    let value = 0.25f32.to_le_bytes();
    r32f.upload_2d_src(
        0,
        0,
        1,
        1,
        TexFormat::R8,
        0x1903,
        TexDataType::Float,
        Some(&value),
        UnpackParams::default(),
    )
    .expect("R32F upload");
    let mut out = [0.0f32; 4];
    assert!(r32f.copy_level_rgba32f(0, 0, &mut out));
    assert_eq!(out, [0.25, 0.0, 0.0, 1.0]);

    // A short client buffer is rejected before any level is installed.
    let mut short = Texture::new(TextureTarget::Tex2D);
    assert_eq!(
        short.upload_2d_src(
            0,
            0,
            2,
            1,
            TexFormat::R8,
            0x1903,
            TexDataType::UnsignedByte,
            Some(&[1]),
            UnpackParams::default(),
        ),
        Err(GL_INVALID_OPERATION)
    );
    assert!(!short.has_level(0, 0));
}

/// sRGB levels decode RGB through the exact LUT on sample and `texelFetch`.
#[test]
pub(super) fn srgb8_alpha8_decodes_with_the_lut() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d_src(
        0,
        0,
        2,
        1,
        TexFormat::Srgb8Alpha8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&[128, 128, 128, 128, 255, 255, 255, 255]),
        UnpackParams::default(),
    )
    .expect("sRGB upload");
    let state = nearest_state(WrapMode::ClampToEdge);
    let first = sample_2d_at(&tex, &state, 0.25, 0.5);
    assert!((first[0] - 0.215_860_5).abs() < 1e-6, "r = {}", first[0]);
    assert!(
        (first[3] - 128.0 / 255.0).abs() < 1e-6,
        "alpha stays linear"
    );
    let second = sample_2d_at(&tex, &state, 0.75, 0.5);
    assert_eq!(second[0], 1.0);

    let fetch = tex.texel_fetch_2d(Lane4::splat_i32(0), Lane4::splat_i32(0), Lane4::zero());
    assert!((fetch[0].to_f32s()[0] - 0.215_860_5).abs() < 1e-6);
}

/// `texStorage2D` with `SRGB8_ALPHA8` must tag every level, so sampling decodes the LUT.
#[test]
pub(super) fn allocate_storage_fmt_keeps_the_srgb_tag() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.allocate_storage_fmt(1, 1, 1, TexFormat::Srgb8Alpha8)
        .expect("storage");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));
    assert!(!tex.is_float_or_int_level(0, 0));
    tex.sub_image_2d(
        0,
        0,
        0,
        0,
        1,
        1,
        TexFormat::Srgb8Alpha8,
        TexDataType::UnsignedByte,
        &[128, 128, 128, 255],
        UnpackParams::default(),
    )
    .expect("sub image");
    let state = nearest_state(WrapMode::ClampToEdge);
    let c = sample_2d_at(&tex, &state, 0.5, 0.5);
    assert!((c[0] - 0.215_860_5).abs() < 1e-6, "r = {}", c[0]);

    // Negative control: the same byte in an RGBA8 level decodes linearly.
    let mut linear = Texture::new(TextureTarget::Tex2D);
    linear
        .allocate_storage_fmt(1, 1, 1, TexFormat::Rgba8)
        .expect("storage");
    assert_eq!(linear.level_format(0, 0), Some(TexFormat::Rgba8));
    linear
        .sub_image_2d(
            0,
            0,
            0,
            0,
            1,
            1,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            &[128, 128, 128, 255],
            UnpackParams::default(),
        )
        .expect("sub image");
    let c = sample_2d_at(&linear, &state, 0.5, 0.5);
    assert!((c[0] - 128.0 / 255.0).abs() < 1e-6, "r = {}", c[0]);

    // Float and integer formats allocate `f32` texels; the legacy bool entry point maps to
    // the format whose storage it names.
    let mut float = Texture::new(TextureTarget::Tex2D);
    float
        .allocate_storage_fmt(1, 1, 1, TexFormat::Rgba32F)
        .expect("storage");
    assert_eq!(float.level_format(0, 0), Some(TexFormat::Rgba32F));
    assert_eq!(float.level_bytes(0, 0), 4);
    assert!(!float.is_float_or_int_level(0, 0));
    assert!(!float.is_float_or_int_level(0, 1));
    let mut legacy = Texture::new(TextureTarget::Tex2D);
    legacy.allocate_storage(1, 2, 2, true).expect("storage");
    assert_eq!(legacy.level_format(0, 0), Some(TexFormat::Rgba32F));
    assert_eq!(legacy.level_bytes(0, 0), 2 * 2 * 4);
    assert!(!legacy.is_float_or_int_level(0, 0));
    assert_eq!(Texture::new(TextureTarget::Tex2D).level_format(0, 0), None);
}

/// An FBO writeback must not strip the sRGB tag from the level it rewrites.
#[test]
pub(super) fn fbo_writeback_keeps_the_srgb_tag() {
    let state = nearest_state(WrapMode::ClampToEdge);
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        1,
        1,
        TexFormat::Srgb8Alpha8,
        TexDataType::UnsignedByte,
        Some(&[128, 128, 128, 255]),
        UnpackParams::default(),
    )
    .expect("sRGB upload");
    let before = sample_2d_at(&tex, &state, 0.5, 0.5)[0];
    tex.upload_2d_flipped(0, 0, 1, 1, &[128, 128, 128, 255]);
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Srgb8Alpha8));
    let after = sample_2d_at(&tex, &state, 0.5, 0.5)[0];
    assert!((before - after).abs() < 1e-6, "{before} vs {after}");

    // The array writeback path keeps the tag and still decodes the layer.
    let mut array = Texture::new(TextureTarget::Tex2DArray);
    array
        .upload_3d(
            0,
            1,
            1,
            2,
            TexFormat::Srgb8Alpha8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&[128, 128, 128, 255, 128, 128, 128, 255]),
            UnpackParams::default(),
        )
        .expect("array upload");
    array.upload_layer_rgba8_flipped(0, 1, 1, 1, &[128, 128, 128, 255]);
    assert!(array.level_format(0, 0).is_some_and(|f| f.is_srgb()));
    let c = sample_array_lane(&array, &state, 0.5, 0.5, 1.0, 0.0);
    assert!((c[0] - 0.215_860_5).abs() < 1e-6, "layer r = {}", c[0]);

    // Negative control: an RGBA8 level stays RGBA8 and reads back linearly.
    let mut plain = Texture::new(TextureTarget::Tex2D);
    plain.upload_2d_flipped(0, 0, 1, 1, &[128, 128, 128, 255]);
    assert_eq!(plain.level_format(0, 0), Some(TexFormat::Rgba8));
    let c = sample_2d_at(&plain, &state, 0.5, 0.5)[0];
    assert!((c - 128.0 / 255.0).abs() < 1e-6, "r = {c}");
}

/// `texStorage3D` keeps every array layer at every level; only a 3D texture halves z.
#[test]
pub(super) fn storage_3d_keeps_array_layers_and_halves_3d_depth() {
    let mut array = Texture::new(TextureTarget::Tex2DArray);
    array
        .storage_3d(4, TexFormat::Rgba8, 8, 8, 8)
        .expect("array storage");
    let depths: Vec<u32> = (0..4).map(|l| array.level_depth(0, l)).collect();
    assert_eq!(depths, vec![8, 8, 8, 8]);
    assert_eq!(array.level_dims(0, 3), Some((1, 1)));
    assert_eq!(array.level_bytes(0, 0), 8 * 8 * 8 * 4);

    let mut volume = Texture::new(TextureTarget::Tex3D);
    volume
        .storage_3d(4, TexFormat::Rgba8, 8, 8, 8)
        .expect("3d storage");
    let depths: Vec<u32> = (0..4).map(|l| volume.level_depth(0, l)).collect();
    assert_eq!(depths, vec![8, 4, 2, 1]);

    // An array's level count is bounded by its image size, not by the layer count.
    let mut flat = Texture::new(TextureTarget::Tex2DArray);
    assert_eq!(flat.storage_3d(4, TexFormat::Rgba8, 2, 2, 64), Err(0x0501));
    assert!(flat.storage_3d(2, TexFormat::Rgba8, 2, 2, 64).is_ok());
    assert_eq!(flat.level_depth(0, 1), 64);
}

/// The upload budget's per-texel width must match what the decoder actually allocates.
#[test]
pub(super) fn storage_bytes_per_texel_matches_the_decoder() {
    let cases = [
        (
            TexFormat::Rgba8,
            0x1908u32,
            TexDataType::UnsignedByte,
            4usize,
            false,
        ),
        (
            TexFormat::Rgba8,
            0x8D99,
            TexDataType::UnsignedByte,
            16,
            true,
        ),
        (TexFormat::Rgba8, 0x1908, TexDataType::Float, 16, true),
        (
            TexFormat::Rgba32F,
            0x1908,
            TexDataType::UnsignedByte,
            4,
            false,
        ),
        (TexFormat::Rgba32F, 0x1908, TexDataType::Float, 16, true),
        (TexFormat::R32F, 0x1903, TexDataType::Float, 4, true),
        (TexFormat::Rg32F, 0x8227, TexDataType::Float, 8, true),
        (
            TexFormat::Rgba8Ui,
            0x1908,
            TexDataType::UnsignedByte,
            4,
            false,
        ),
    ];
    let bytes = vec![0u8; 64];
    for (internal, src_format, ty, want, float) in cases {
        assert_eq!(
            Texture::storage_bytes_per_texel(internal, src_format, ty),
            want
        );
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            2,
            2,
            internal,
            src_format,
            ty,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        assert_eq!(
            tex.level_bytes(0, 0) / 4,
            want,
            "decoder disagrees for {internal:?}"
        );
        assert_eq!(tex.is_float_or_int_level(0, 0), float);
    }
}

/// `textureCubeLodEXT` must select and blend the requested mip levels.
#[test]
pub(super) fn cube_lod_selects_level_zero_one_and_trilinear() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        tex.upload_2d(
            face,
            0,
            4,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255u8, 0, 0, 255].repeat(16)),
            UnpackParams::default(),
        )
        .expect("level 0");
        tex.upload_2d(
            face,
            1,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[0u8, 255, 0, 255].repeat(4)),
            UnpackParams::default(),
        )
        .expect("level 1");
    }
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    let dir = |lod: f32| {
        let x = Lane16::splat_f32(0.0);
        let y = Lane16::splat_f32(0.0);
        let z = Lane16::splat_f32(1.0);
        let l = Lane16::splat_f32(lod);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
        [
            out[0].0[0].to_f32s()[0],
            out[1].0[0].to_f32s()[0],
            out[2].0[0].to_f32s()[0],
        ]
    };
    let level0 = dir(0.0);
    assert!(
        (level0[0] - 1.0).abs() < 1e-6 && level0[1].abs() < 1e-6,
        "{level0:?}"
    );
    let level1 = dir(1.0);
    assert!(
        level1[0].abs() < 1e-6 && (level1[1] - 1.0).abs() < 1e-6,
        "{level1:?}"
    );
    let half = dir(0.5);
    assert!(
        (half[0] - 0.5).abs() < 1e-6 && (half[1] - 0.5).abs() < 1e-6,
        "{half:?}"
    );
}

/// `sampler2DShadow` evaluates `D_ref op D_t` (ES 3.0 §3.8.14) and filters the results.
#[test]
pub(super) fn shadow_compare_and_pcf_bilinear() {
    let depth_2x2 = |values: [f32; 4]| {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_depth_f32(0, 0, 2, 2, &values).expect("depth");
        tex
    };
    let uniform = depth_2x2([0.5; 4]);
    let nearest = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        compare_mode: 0x884E,
        compare_func: 0x0203,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &uniform, nearest));
    // `ref_z <= depth` is lit; `ref_z > depth` is shadowed.
    assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.25), 1.0);
    assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.75), 0.0);
    assert_eq!(shadow_at(&bound, 0.75, 0.75, 0.25), 1.0);
    // GREATER compares the same two operands, so it inverts the LEQUAL result.
    let greater = SamplerState {
        compare_func: 0x0204,
        ..nearest
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &uniform, greater));
    assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.25), 0.0);
    assert_eq!(shadow_at(&bound, 0.25, 0.25, 0.75), 1.0);
    // Half the 2x2 taps pass at `ref_z = 0.5`, so the bilinear PCF is 0.5.
    let split = depth_2x2([0.2, 0.8, 0.2, 0.8]);
    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        ..nearest
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &split, linear));
    let pcf = shadow_at(&bound, 0.5, 0.5, 0.5);
    assert!((pcf - 0.5).abs() < 1e-6, "2x2 PCF = {pcf}");
    // Three of four taps pass here, so GREATER turns 0.75 into 0.25.
    let asym = depth_2x2([0.2, 0.8, 0.8, 0.8]);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &asym, linear));
    let lequal = shadow_at(&bound, 0.5, 0.5, 0.5);
    assert!((lequal - 0.75).abs() < 1e-6, "LEQUAL PCF = {lequal}");
    let greater = SamplerState {
        compare_func: 0x0204,
        ..linear
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &asym, greater));
    let flipped = shadow_at(&bound, 0.5, 0.5, 0.5);
    assert!((flipped - 0.25).abs() < 1e-6, "GREATER PCF = {flipped}");
}

pub(super) fn gradient_3d(width: u32, height: u32, depth: u32) -> Texture {
    let mut bytes = Vec::new();
    for z in 0..depth {
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[
                    (x * 37 + y * 11 + z * 5) as u8,
                    (x * 5 + y * 91 + z * 7) as u8,
                    (x * 173 + y * 29 + z * 13) as u8,
                    (x * 61 + y * 7 + z * 3 + 255) as u8,
                ]);
            }
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex3D);
    tex.upload_3d(
        0,
        width,
        height,
        depth,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("3d upload");
    tex
}

/// Batched 3D RGBA8 sampling must match the per-lane reference across wraps and filters.
#[test]
pub(super) fn sample_3d_16_fast_path_matches_per_lane_reference() {
    let us = [
        [-1.25f32, -0.0, 0.13, 0.5],
        [0.87, 1.0, 2.3, 0.0],
        [-0.7, 0.25, 1.0, 0.75],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let ws = [
        [0.37f32, 0.81, -0.5, 1.7],
        [0.0, 0.5, 1.0, 2.5],
        [-1.1, 0.2, 0.9, 0.4],
        [0.5, 0.25, 0.75, 0.125],
    ];
    let (u, v, w) = (lanes16(&us), lanes16(&vs), lanes16(&ws));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let mut fast_hits = 0usize;
    for (dw, dh, dd) in [(4u32, 4u32, 4u32), (5, 3, 2)] {
        let tex = gradient_3d(dw, dh, dd);
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            for wrap_s in wraps {
                for wrap_t in wraps {
                    for wrap_r in wraps {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            wrap_r,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, &tex, state));
                        let mut out = [Lane16::zero(); 4];
                        bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
                        let mut fast = [Lane16::zero(); 4];
                        let fast_ok =
                            sample_3d_batch_fast(&tex, &state, &u, &v, &w, None, 0xF, &mut fast);
                        fast_hits += usize::from(fast_ok);
                        let mirror = [wrap_s, wrap_t, wrap_r].contains(&WrapMode::MirroredRepeat);
                        let tol = if filter == FilterMode::Linear && mirror {
                            1e-5
                        } else {
                            0.0
                        };
                        for q in 0..4 {
                            for lane in 0..4 {
                                let want = sample_3d_lane(
                                    &tex,
                                    &state,
                                    us[q][lane],
                                    vs[q][lane],
                                    ws[q][lane],
                                    0.0,
                                );
                                for c in 0..4 {
                                    let got = out[c].0[q].to_f32s()[lane];
                                    let case = format!(
                                        "{dw}x{dh}x{dd} {filter:?} {wrap_s:?} \
                                             {wrap_t:?} {wrap_r:?} q{q} l{lane} c{c}"
                                    );
                                    assert_close(got, want[c], tol, &case);
                                    if fast_ok {
                                        let got_fast = fast[c].0[q].to_f32s()[lane];
                                        assert_close(got_fast, want[c], tol, &case);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(fast_hits > 0, "3D fast path never selected");
}

/// Explicit 3D LODs cover single-level plans, mip blends and divergent lane levels.
#[test]
pub(super) fn sample_3d_lod_16_matches_per_lane_reference_for_mips_and_edge_lods() {
    let mut tex = gradient_3d(4, 4, 4);
    tex.generate_mipmaps();
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.02, 0.51, 0.99, 0.25],
        [-1.2, 1.7, 2.5, -3.9],
        [0.5, 0.25, 0.75, 0.125],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let ws = [
        [0.37f32, 0.81, -0.5, 1.7],
        [0.0, 0.5, 1.0, 2.5],
        [-1.1, 0.2, 0.9, 0.4],
        [0.5, 0.25, 0.75, 0.125],
    ];
    let (u, v, w) = (lanes16(&us), lanes16(&vs), lanes16(&ws));
    let lods = [
        Lane16::splat_f32(0.0),
        Lane16::splat_f32(1.0),
        Lane16::splat_f32(1.5),
        Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 * 0.5)),
        Lane16::from_array(core::array::from_fn(|i| {
            if i % 4 == 0 {
                f32::NAN
            } else {
                1.2
            }
        })),
    ];
    for mip in [
        MipFilterMode::None,
        MipFilterMode::Nearest,
        MipFilterMode::Linear,
    ] {
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: mip,
                wrap_s: WrapMode::MirroredRepeat,
                wrap_t: WrapMode::ClampToEdge,
                wrap_r: WrapMode::Repeat,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for lod in &lods {
                let mut out = [Lane16::zero(); 4];
                bound.sample_3d_lod_16(0, &u, &v, &w, lod, &Lane16::all_ones(), &mut out);
                for q in 0..4 {
                    for lane in 0..4 {
                        let want = sample_3d_lane(
                            &tex,
                            &state,
                            us[q][lane],
                            vs[q][lane],
                            ws[q][lane],
                            lod.0[q].to_f32s()[lane],
                        );
                        for c in 0..4 {
                            let got = out[c].0[q].to_f32s()[lane];
                            let tol = if filter == FilterMode::Linear {
                                1e-5
                            } else {
                                0.0
                            };
                            assert_close(
                                got,
                                want[c],
                                tol,
                                &format!("{mip:?} {filter:?} q{q} l{lane} c{c}"),
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn gradient_array(width: u32, height: u32, layers: u32) -> Texture {
    let mut bytes = Vec::new();
    for z in 0..layers {
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[
                    (x * 37 + y * 11 + z * 5) as u8,
                    (x * 5 + y * 91 + z * 7) as u8,
                    (x * 173 + y * 29 + z * 13) as u8,
                    (x * 61 + y * 7 + z * 3 + 255) as u8,
                ]);
            }
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2DArray);
    tex.upload_3d(
        0,
        width,
        height,
        layers,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("array upload");
    tex
}

/// Mixed-layer array batches take the batched RGBA8 path and match the scalar reference.
#[test]
pub(super) fn sample_array_16_fast_path_matches_per_lane_reference() {
    let us = [
        [-1.25f32, -0.0, 0.13, 0.5],
        [0.87, 1.0, 2.3, 0.0],
        [-0.7, 0.25, 1.0, 0.75],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let layers = lanes16(&[
        [-1.0f32, 0.0, 1.5, 2.9],
        [f32::NAN, f32::INFINITY, 0.49, 1.51],
        [2.0, 0.5, 1.0, -3.0],
        [0.0, 1.0, 0.0, 1.0],
    ]);
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let mut fast_hits = 0usize;
    for (aw, ah, al) in [(4u32, 4u32, 3u32), (5, 3, 2)] {
        let tex = gradient_array(aw, ah, al);
        assert_eq!(uniform_array_layer(&layers, 0xF, al), None);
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
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_2d_array_16(0, &u, &v, &layers, &Lane16::all_ones(), &mut out);
                    let (levels, _) = tex.level_window(0, &state).expect("window");
                    let mut fast = [Lane16::zero(); 4];
                    let fast_ok =
                        sample_array_16_fast(levels, &state, &u, &v, &layers, None, 0xF, &mut fast);
                    fast_hits += usize::from(fast_ok);
                    let mirror = [wrap_s, wrap_t].contains(&WrapMode::MirroredRepeat);
                    let tol = if filter == FilterMode::Linear && mirror {
                        1e-5
                    } else {
                        0.0
                    };
                    for q in 0..4 {
                        for lane in 0..4 {
                            let want = sample_array_lane(
                                &tex,
                                &state,
                                us[q][lane],
                                vs[q][lane],
                                layers.0[q].to_f32s()[lane],
                                0.0,
                            );
                            for c in 0..4 {
                                let got = out[c].0[q].to_f32s()[lane];
                                let case = format!(
                                    "{aw}x{ah}x{al} {filter:?} {wrap_s:?} \
                                         {wrap_t:?} q{q} l{lane} c{c}"
                                );
                                assert_close(got, want[c], tol, &case);
                                if fast_ok {
                                    let got_fast = fast[c].0[q].to_f32s()[lane];
                                    assert_close(got_fast, want[c], tol, &case);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(fast_hits > 0, "array fast path never selected");
}

/// Array explicit LODs and sRGB levels keep parity with the per-lane reference.
#[test]
pub(super) fn sample_array_lod_16_matches_per_lane_reference_for_mips_and_srgb() {
    let mut tex = gradient_array(4, 4, 3);
    tex.generate_mipmaps();
    let us = [
        [0.13f32, 0.37, 0.61, 0.89],
        [0.02, 0.51, 0.99, 0.25],
        [-1.2, 1.7, 2.5, -3.9],
        [0.5, 0.25, 0.75, 0.125],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let layers = lanes16(&[
        [-1.0f32, 0.0, 1.5, 2.9],
        [f32::NAN, f32::INFINITY, 0.49, 1.51],
        [2.0, 0.5, 1.0, -3.0],
        [0.0, 1.0, 0.0, 1.0],
    ]);
    let (u, v) = (lanes16(&us), lanes16(&vs));
    let lods = [
        Lane16::splat_f32(0.0),
        Lane16::splat_f32(1.0),
        Lane16::splat_f32(1.5),
        Lane16::from_array(core::array::from_fn(|i| (i % 4) as f32 * 0.5)),
    ];
    for mip in [
        MipFilterMode::None,
        MipFilterMode::Nearest,
        MipFilterMode::Linear,
    ] {
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: mip,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for lod in &lods {
                let mut out = [Lane16::zero(); 4];
                bound.sample_2d_array_lod_16(
                    0,
                    &u,
                    &v,
                    &layers,
                    lod,
                    &Lane16::all_ones(),
                    &mut out,
                );
                for q in 0..4 {
                    for lane in 0..4 {
                        let want = sample_array_lane(
                            &tex,
                            &state,
                            us[q][lane],
                            vs[q][lane],
                            layers.0[q].to_f32s()[lane],
                            lod.0[q].to_f32s()[lane],
                        );
                        for c in 0..4 {
                            let got = out[c].0[q].to_f32s()[lane];
                            assert_close(
                                got,
                                want[c],
                                0.0,
                                &format!("{mip:?} {filter:?} q{q} l{lane} c{c}"),
                            );
                        }
                    }
                }
            }
        }
    }
    let mut srgb = gradient_array(2, 2, 2);
    srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::None,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &srgb, state));
    let u2 = Lane16::splat_f32(0.25);
    let v2 = Lane16::splat_f32(0.75);
    let l2 = Lane16::splat_f32(1.0);
    let mut out = [Lane16::zero(); 4];
    bound.sample_2d_array_16(0, &u2, &v2, &l2, &Lane16::all_ones(), &mut out);
    let want = sample_array_lane(&srgb, &state, 0.25, 0.75, 1.0, 0.0);
    for c in 0..4 {
        assert_close(
            out[c].0[0].to_f32s()[0],
            want[c],
            0.0,
            &format!("srgb channel {c}"),
        );
    }
}

pub(super) fn gradient_depth(width: u32, height: u32) -> Texture {
    let mut depths = Vec::new();
    for y in 0..height {
        for x in 0..width {
            depths.push(((x * 7 + y * 13) % 17) as f32 / 16.0);
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_depth_f32(0, 0, width, height, &depths)
        .expect("depth");
    tex
}

/// Batched shadow sampling matches the per-lane reference for all formats and wraps.
#[test]
pub(super) fn sample_2d_shadow_16_fast_path_matches_per_lane_reference() {
    let us = [
        [-1.25f32, -0.0, 0.13, 0.5],
        [0.87, 1.0, 2.3, 0.0],
        [-0.7, 0.25, 1.0, 0.75],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let vs = [
        [0.21f32, 0.43, 0.67, 0.93],
        [0.99, 0.01, 0.5, 0.75],
        [1.3, -2.1, 0.0, 4.4],
        [0.25, 0.5, 0.75, 0.125],
    ];
    let refs = [
        [0.0f32, 0.25, 0.5, 0.75],
        [1.0, -1.0, 2.0, 0.3],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.6],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
        Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
        Lane4::all_ones(),
    ]);
    let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    let funcs = [
        0x0200u32, 0x0201, 0x0202, 0x0203, 0x0204, 0x0205, 0x0206, 0x1234,
    ];
    let mut textures = Vec::new();
    for (w, h) in [(4u32, 4u32), (5, 3)] {
        textures.push(gradient_depth(w, h));
        let mut f32_tex = Texture::new(TextureTarget::Tex2D);
        let mut floats = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let d = ((x * 7 + y * 13) % 17) as f32 / 16.0;
                floats.extend_from_slice(&[d, 0.0, 0.0, 1.0]);
            }
        }
        f32_tex.upload_rgba32f(0, 0, w, h, &floats).expect("f32");
        textures.push(f32_tex);
        let mut u8_tex = Texture::new(TextureTarget::Tex2D);
        let mut bytes = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let d = (((x * 7 + y * 13) % 17) * 255 / 16) as u8;
                bytes.extend_from_slice(&[d, 0, 0, 255]);
            }
        }
        u8_tex
            .upload_2d(
                0,
                0,
                w,
                h,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("u8");
        textures.push(u8_tex);
    }
    for tex in &textures {
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            for wrap_s in wraps {
                for wrap_t in wraps {
                    let mirror = [wrap_s, wrap_t].contains(&WrapMode::MirroredRepeat);
                    let tol = if filter == FilterMode::Linear && mirror {
                        1e-5
                    } else {
                        0.0
                    };
                    for &func in &funcs {
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s,
                            wrap_t,
                            compare_mode: 0x884E,
                            compare_func: func,
                            ..SamplerState::default()
                        };
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, tex, state));
                        let out = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
                        let got = out.to_array();
                        for q in 0..4 {
                            for lane in 0..4 {
                                let is_active = lane_f32(active.0[q], lane) != 0.0;
                                let want = if is_active {
                                    sample_shadow_lane(
                                        tex,
                                        &state,
                                        lane_f32(u.0[q], lane).to_bits(),
                                        lane_f32(v.0[q], lane).to_bits(),
                                        lane_f32(rz.0[q], lane).to_bits(),
                                    )
                                } else {
                                    0.0
                                };
                                let idx = q * 4 + lane;
                                assert_close(
                                    got[idx],
                                    want,
                                    tol,
                                    &format!(
                                        "{filter:?} {wrap_s:?} {wrap_t:?} {func:#x} \
                                             q{q} l{lane}"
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

/// Truncated float and byte texels read as zero like the scalar shadow reference.
#[test]
pub(super) fn sample_2d_shadow_16_truncated_sources_match_scalar() {
    for (format, data) in [
        (
            TexFormat::Rgba32F,
            TexelData::F32(Rc::new(vec![0.25, 0.75, 0.5, 1.0, 0.1])),
        ),
        (
            TexFormat::Rgba8,
            TexelData::U8(Rc::new(vec![64, 128, 192, 255, 32])),
        ),
    ] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.faces[0].push(MipLevel {
            width: 2,
            height: 2,
            depth: 1,
            format,
            data,
            y_flipped: false,
            gl_internal_format: 0,
            gl_type: 0,
        });
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            compare_mode: 0x884E,
            compare_func: 0x0203,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let u = lanes16(&[[0.25, 0.75, 0.25, 0.75]; 4]);
        let v = lanes16(&[[0.25, 0.25, 0.75, 0.75]; 4]);
        let rz = Lane16::splat_f32(0.5);
        let active = Lane16::all_ones();
        let out = bound
            .sample_2d_shadow_16(0, &u, &v, &rz, &active)
            .to_array();
        for q in 0..4 {
            for lane in 0..4 {
                let want = sample_shadow_lane(
                    &tex,
                    &state,
                    lane_f32(u.0[q], lane).to_bits(),
                    lane_f32(v.0[q], lane).to_bits(),
                    0.5f32.to_bits(),
                );
                assert_eq!(
                    out[q * 4 + lane].to_bits(),
                    want.to_bits(),
                    "{format:?} q{q} l{lane}"
                );
            }
        }
    }
}

/// Tight clamp depth shadow kernel matches scalar at edges, out-of-range coordinates,
/// partial active masks, and special reference depths for both compares and filters.
#[test]
pub(super) fn sample_2d_shadow_depth_clamp_fast_path_matches_scalar_at_edges() {
    let us = [
        [-0.25f32, 0.0, 0.999, 1.0],
        [1.25, 0.5, -1.5, 2.0],
        [0.5, 0.0, 0.25, 0.75],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
    ];
    let vs = [
        [0.0f32, 0.999, 1.0, -0.25],
        [0.25, 1.25, 0.5, -1.0],
        [1.0, 0.0, 0.75, 0.25],
        [0.5, 0.5, 0.5, 0.5],
    ];
    let refs = [
        [0.0f32, 0.25, 0.5, 0.75],
        [1.0, -0.0, 1.5, -0.5],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.125],
        [0.5, 0.25, 0.75, 0.0],
    ];
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::from_f32s(1.0, 0.0, 1.0, 0.0),
        Lane4::zero(),
        Lane4::from_f32s(0.0, 1.0, 0.0, 1.0),
    ]);
    let (u, v, rz) = (lanes16(&us), lanes16(&vs), lanes16(&refs));
    for (w, h) in [(8u32, 8u32), (5, 3)] {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let depths: Vec<f32> = (0..(w * h) as usize)
            .map(|i| ((i * 7) % 17) as f32 / 16.0)
            .collect();
        tex.upload_depth_f32(0, 0, w, h, &depths)
            .expect("depth level");
        for filter in [FilterMode::Nearest, FilterMode::Linear] {
            for func in [0x0201u32, 0x0203] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: WrapMode::ClampToEdge,
                    wrap_t: WrapMode::ClampToEdge,
                    compare_mode: 0x884E,
                    compare_func: func,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let got = bound
                    .sample_2d_shadow_16(0, &u, &v, &rz, &active)
                    .to_array();
                for q in 0..4 {
                    for l in 0..4 {
                        let is_active = lane_f32(active.0[q], l) != 0.0;
                        let want = if is_active {
                            sample_shadow_lane(
                                &tex,
                                &state,
                                lane_f32(u.0[q], l).to_bits(),
                                lane_f32(v.0[q], l).to_bits(),
                                lane_f32(rz.0[q], l).to_bits(),
                            )
                        } else {
                            0.0
                        };
                        assert_eq!(
                            got[q * 4 + l].to_bits(),
                            want.to_bits(),
                            "{w}x{h} {filter:?} {func:#x} q{q} l{l}"
                        );
                    }
                }
            }
        }
        // Negative control: a non-clamp wrap keeps the generic path and matches scalar.
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            compare_mode: 0x884E,
            compare_func: 0x0203,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let got = bound
            .sample_2d_shadow_16(0, &u, &v, &rz, &active)
            .to_array();
        for q in 0..4 {
            for l in 0..4 {
                let is_active = lane_f32(active.0[q], l) != 0.0;
                let want = if is_active {
                    sample_shadow_lane(
                        &tex,
                        &state,
                        lane_f32(u.0[q], l).to_bits(),
                        lane_f32(v.0[q], l).to_bits(),
                        lane_f32(rz.0[q], l).to_bits(),
                    )
                } else {
                    0.0
                };
                assert_eq!(
                    got[q * 4 + l].to_bits(),
                    want.to_bits(),
                    "repeat {w}x{h} q{q} l{l}"
                );
            }
        }
    }
}

/// A single layer for the whole batch takes the 16-wide kernel and must match the per-lane
/// `sample_array_lane` reference, including when the lanes disagree on the layer.
#[test]
pub(super) fn array_same_layer_batch_matches_the_per_lane_reference() {
    let mut tex = Texture::new(TextureTarget::Tex2DArray);
    // 5x3, three layers, NPOT so the row-major gather is the one under test.
    let mut data = Vec::new();
    for layer in 0..3u32 {
        for y in 0..3u32 {
            for x in 0..5u32 {
                data.extend_from_slice(&[
                    (x * 37 + y * 11 + layer * 5) as u8,
                    (x * 5 + y * 91 + layer) as u8,
                    (x * 173 + y * 29) as u8,
                    255,
                ]);
            }
        }
    }
    tex.upload_3d(
        0,
        5,
        3,
        3,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&data),
        UnpackParams::default(),
    )
    .expect("array upload");
    let us = [-1.25f32, 0.0, 0.5, 1.0];
    let vs = [0.0f32, 0.25, 0.75, 1.0];
    let uq: [[f32; 4]; 4] = core::array::from_fn(|q| [us[q]; 4]);
    let vq: [[f32; 4]; 4] = core::array::from_fn(|q| [vs[q]; 4]);
    let (u, v) = (lanes16(&uq), lanes16(&vq));
    let wraps = [
        WrapMode::Repeat,
        WrapMode::ClampToEdge,
        WrapMode::MirroredRepeat,
    ];
    for filter in [FilterMode::Linear, FilterMode::Nearest] {
        let tol = if filter == FilterMode::Linear {
            FIXED_STEP
        } else {
            0.0
        };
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
                // One layer for all 16 lanes, and a second batch that mixes layers per lane.
                let batches = [
                    Lane16::splat_f32(1.0),
                    Lane16::from_array(core::array::from_fn(|i| (i % 3) as f32)),
                ];
                for layers in batches {
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_2d_array_16(0, &u, &v, &layers, &Lane16::all_ones(), &mut out);
                    for q in 0..4 {
                        for lane in 0..4 {
                            let layer = layers.0[q].to_f32s()[lane];
                            let want = sample_array_lane(&tex, &state, us[q], vs[q], layer, 0.0);
                            for c in 0..4 {
                                assert_close(
                                    out[c].0[q].to_f32s()[lane],
                                    want[c],
                                    tol,
                                    &format!("{filter:?} {wrap_s:?} {wrap_t:?} q{q} l{lane} c{c}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Explicit-LOD cube batches match the per-lane scalar sampler bit for bit for RGBA16F
/// across all six faces, integer and fractional LODs, and cross-face quads.
#[test]
pub(super) fn cube_lod_16_f16_matches_scalar_bit_exact_across_faces_and_lods() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for face in 0..6u32 {
        for (level, size) in [(0usize, 4u32), (1, 2), (2, 1)] {
            let mut bytes = Vec::new();
            for y in 0..size {
                for x in 0..size {
                    let rgba = [
                        (x as f32 + face as f32 * 0.25 + level as f32) * 0.125 - 0.5,
                        (y as f32 - face as f32 * 0.125) * 0.25,
                        ((x + y + face + level as u32) % 4) as f32 * 0.25 - 0.375,
                        if (x + y + face) % 3 == 0 { 0.0 } else { 1.0 },
                    ];
                    for h in rgba.map(f32_to_f16) {
                        bytes.extend_from_slice(&h.to_le_bytes());
                    }
                }
            }
            tex.upload_2d(
                face as usize,
                level,
                size,
                size,
                TexFormat::Rgba16F,
                TexDataType::HalfFloat,
                Some(&bytes),
                UnpackParams::default(),
            )
            .expect("cube f16 upload");
        }
    }
    let dirs: [[[f32; 3]; 4]; 4] = [
        [
            [1.0, 0.1, -0.2],
            [1.0, 0.3, 0.1],
            [1.0, -0.2, 0.25],
            [1.0, -0.35, -0.15],
        ],
        [
            [0.2, 1.0, 0.3],
            [-0.15, 1.0, -0.25],
            [0.35, 1.0, 0.1],
            [-0.3, 1.0, -0.4],
        ],
        [
            [-0.2, 0.15, 1.0],
            [0.3, -0.25, 1.0],
            [-0.4, -0.1, 1.0],
            [0.1, 0.35, 1.0],
        ],
        [
            [-1.0, 0.2, 0.3],
            [0.1, -1.0, 0.2],
            [0.2, 0.3, -1.0],
            [1.0, 0.1, -0.2],
        ],
    ];
    let xq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][0]));
    let yq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][1]));
    let zq: [[f32; 4]; 4] = core::array::from_fn(|q| core::array::from_fn(|l| dirs[q][l][2]));
    let (x, y, z) = (lanes16(&xq), lanes16(&yq), lanes16(&zq));
    for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
        for mip in [
            MipFilterMode::None,
            MipFilterMode::Nearest,
            MipFilterMode::Linear,
        ] {
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: mip,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                for lod in [0.0f32, 0.5, 1.0, 1.25, 2.0, 3.0] {
                    let l = Lane16::splat_f32(lod);
                    let mut out = [Lane16::zero(); 4];
                    bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
                    for q in 0..4 {
                        let want = tex.sample_cube_lod(&state, x.0[q], y.0[q], z.0[q], l.0[q]);
                        for c in 0..4 {
                            for lane in 0..4 {
                                assert_eq!(
                                    out[c].0[q].to_f32s()[lane].to_bits(),
                                    want[c].to_f32s()[lane].to_bits(),
                                    "{wrap:?} {mip:?} {filter:?} lod {lod} q{q} c{c} l{lane}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Same-face cube quads at an explicit LOD take the 16-wide kernel; the per-lane
/// `sample_cube_lod` reference must agree within one fixed-point step.
#[test]
pub(super) fn cube_lod_same_face_matches_the_per_lane_sampler() {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        let bytes: Vec<u8> = (0..9)
            .flat_map(|i| {
                let face = face as u32;
                [
                    (i * 7 + face * 3) as u8,
                    (i * 11) as u8,
                    (i * 5 + face) as u8,
                    255,
                ]
            })
            .collect();
        tex.upload_2d(
            face,
            0,
            3,
            3,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("face level 0");
        tex.upload_2d(
            face,
            1,
            1,
            1,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[10u8, 20, 30, 255]),
            UnpackParams::default(),
        )
        .expect("face level 1");
    }
    // Four directions that all land on +Z, so the quad stays on one face.
    let dirs = [
        [0.05f32, 0.05, 1.0],
        [0.1, -0.05, 1.0],
        [-0.1, 0.1, 1.0],
        [0.0, -0.1, 1.0],
    ];
    let xq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][0]; 4]);
    let yq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][1]; 4]);
    let zq: [[f32; 4]; 4] = core::array::from_fn(|q| [dirs[q][2]; 4]);
    let (x, y, z) = (lanes16(&xq), lanes16(&yq), lanes16(&zq));
    for mip in [
        MipFilterMode::None,
        MipFilterMode::Nearest,
        MipFilterMode::Linear,
    ] {
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let state = SamplerState {
                min_filter: filter,
                mag_filter: filter,
                mip_filter: mip,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let tol = if filter == FilterMode::Linear {
                FIXED_STEP
            } else {
                0.0
            };
            for lod in [0.0f32, 0.5, 1.0, 3.0] {
                let l = Lane16::splat_f32(lod);
                let mut out = [Lane16::zero(); 4];
                bound.sample_cube_lod_16(0, &x, &y, &z, &l, &Lane16::all_ones(), &mut out);
                for (q, d) in dirs.iter().enumerate() {
                    let want = tex.sample_cube_lod(
                        &state,
                        Lane4::splat_f32(d[0]),
                        Lane4::splat_f32(d[1]),
                        Lane4::splat_f32(d[2]),
                        Lane4::splat_f32(lod),
                    );
                    for c in 0..4 {
                        for lane in 0..4 {
                            assert_close(
                                out[c].0[q].to_f32s()[lane],
                                want[c].to_f32s()[lane],
                                tol,
                                &format!("{mip:?} {filter:?} lod {lod} q{q} c{c} l{lane}"),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A plain top-down `RGBA` upload is one contiguous copy and must match the decoder,
/// while every `UNPACK` transform still runs through the general path.
#[test]
pub(super) fn direct_rgba_upload_matches_the_decoder_and_keeps_unpack_transforms() {
    let bytes: Vec<u8> = (0..16u32 * 4).map(|i| (i * 7) as u8).collect();
    let mut direct = Texture::new(TextureTarget::Tex2D);
    direct
        .upload_2d_src(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("direct upload");
    assert_eq!(direct.copy_rgba8(0, 0).expect("level 0").2, bytes);
    // Negative control: `flip_y` still reverses the rows.
    let mut flipped = Texture::new(TextureTarget::Tex2D);
    flipped
        .upload_2d_src(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams {
                flip_y: true,
                ..UnpackParams::default()
            },
        )
        .expect("flipped upload");
    let want: Vec<u8> = (0..4)
        .rev()
        .flat_map(|row| bytes[row * 16..row * 16 + 16].to_vec())
        .collect();
    assert_eq!(flipped.copy_rgba8(0, 0).expect("level 0").2, want);
    // Negative control: a padded row stride still decodes row by row.
    let mut padded = Vec::new();
    for row in 0..3usize {
        padded.extend_from_slice(&bytes[row * 16..row * 16 + 12]);
        padded.extend_from_slice(&[0u8; 4]);
    }
    let mut wide = Texture::new(TextureTarget::Tex2D);
    wide.upload_2d_src(
        0,
        0,
        3,
        3,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&padded),
        UnpackParams {
            alignment: 8,
            ..UnpackParams::default()
        },
    )
    .expect("padded upload");
    let got = wide.copy_rgba8(0, 0).expect("level 0").2;
    let want: Vec<u8> = (0..3)
        .flat_map(|row| bytes[row * 16..row * 16 + 12].to_vec())
        .collect();
    assert_eq!(got, want, "padded rows decode to the same texels");
    // A short buffer is rejected before any level is installed.
    let mut short = Texture::new(TextureTarget::Tex2D);
    assert_eq!(
        short.upload_2d_src(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            0x1908,
            TexDataType::UnsignedByte,
            Some(&bytes[..60]),
            UnpackParams::default(),
        ),
        Err(GL_INVALID_OPERATION)
    );
    assert!(!short.has_level(0, 0));
    // `RGBA32F` keeps its bits through the same contiguous path.
    let mut floats = Vec::new();
    for i in 0..4u32 {
        for c in 0..4u32 {
            floats.extend_from_slice(&((i * 4 + c) as f32 * 0.25).to_le_bytes());
        }
    }
    let mut ftex = Texture::new(TextureTarget::Tex2D);
    ftex.upload_2d_src(
        0,
        0,
        2,
        2,
        TexFormat::Rgba32F,
        0x1908,
        TexDataType::Float,
        Some(&floats),
        UnpackParams::default(),
    )
    .expect("float upload");
    let mut out = [0.0f32; 16];
    assert!(ftex.copy_level_rgba32f(0, 0, &mut out));
    for (i, slot) in out.iter().enumerate() {
        assert_eq!(
            slot.to_bits(),
            (i as f32 * 0.25).to_bits(),
            "float texel {i}"
        );
    }
}

/// `texelFetch` batches `RGBA32F` levels with no normalization and the same zero fill.
#[test]
pub(super) fn texel_fetch_2d_16_batches_float_levels() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    let mut bytes = Vec::new();
    for i in 0..6u32 {
        for c in 0..4u32 {
            bytes.extend_from_slice(&((i * 4 + c) as f32 + 0.5).to_le_bytes());
        }
    }
    tex.upload_2d_src(
        0,
        0,
        3,
        2,
        TexFormat::Rgba32F,
        0x1908,
        TexDataType::Float,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("float upload");
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, SamplerState::default()));
    let xs = [[-1, 0, 2, 3], [1, 2, 0, 1], [0, 2, 1, 3], [1, 0, 2, 1]];
    let ys = [[0, 1, 0, 1], [1, 0, 2, 1], [0, 1, 0, 1], [2, 0, 1, 1]];
    let x = lanes16_i32(&xs);
    let y = lanes16_i32(&ys);
    let mut out = [Lane16::zero(); 4];
    bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &Lane16::all_ones(), &mut out);
    for q in 0..4 {
        for lane in 0..4 {
            let (ix, iy) = (xs[q][lane], ys[q][lane]);
            let want = if (0..3).contains(&ix) && (0..2).contains(&iy) {
                let index = iy as usize * 3 + ix as usize;
                index as f32 * 4.0 + 0.5
            } else {
                0.0
            };
            assert_eq!(
                out[0].0[q].to_f32s()[lane],
                want,
                "q{q} l{lane} ({ix}, {iy})"
            );
        }
    }
    // Negative control: the U8 path normalizes, this one keeps the raw float.
    assert!(out[0].0[0].to_f32s()[1] > 1.0);
}

/// RGBA32F `texelFetch` batches and 4-lane fetches stay bit-exact in bounds and zero
/// outside `0..w x 0..h`, including negative, over-width, over-height and partial masks.
#[test]
pub(super) fn texel_fetch_2d_rgba32f_bit_exact_with_out_of_bounds_and_partial_masks() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    let mut floats = Vec::new();
    for i in 0..6u32 {
        floats.extend_from_slice(&[
            i as f32 + 0.125,
            -(i as f32) * 0.5,
            -0.0,
            f32::from_bits(0x7fc0_0000 | i),
        ]);
    }
    tex.faces[0].push(MipLevel {
        width: 3,
        height: 2,
        depth: 1,
        format: TexFormat::Rgba32F,
        data: TexelData::F32(Rc::new(floats.clone())),
        y_flipped: false,
        gl_internal_format: 0,
        gl_type: 0,
    });
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, SamplerState::default()));
    let xs = [[-1, 0, 2, 3], [1, 2, 0, 1], [0, 2, 1, 3], [1, 0, 2, 1]];
    let ys = [[0, 1, 0, 1], [1, 0, 2, 1], [0, 1, 0, 1], [2, 0, 1, 1]];
    let (x, y) = (lanes16_i32(&xs), lanes16_i32(&ys));
    let active = Lane16::from_array(core::array::from_fn(|i| {
        if i < 4 || (8..12).contains(&i) {
            1.0
        } else {
            0.0
        }
    }))
    .gt(Lane16::zero());
    let mut out = [Lane16::splat_f32(7.0); 4];
    bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
    let expected = |ix: i32, iy: i32, c: usize| -> f32 {
        if (0..3).contains(&ix) && (0..2).contains(&iy) {
            floats[(iy as usize * 3 + ix as usize) * 4 + c]
        } else {
            0.0
        }
    };
    for q in 0..4 {
        let on = q == 0 || q == 2;
        for lane in 0..4 {
            for (c, out_c) in out.iter().enumerate() {
                let want = if on {
                    expected(xs[q][lane], ys[q][lane], c)
                } else {
                    0.0
                };
                assert_eq!(
                    out_c.0[q].to_f32s()[lane].to_bits(),
                    want.to_bits(),
                    "batch q{q} l{lane} c{c}"
                );
            }
        }
    }
    for q in 0..4 {
        let xq = Lane4::from_bits(xs[q].map(|v| v as u32));
        let yq = Lane4::from_bits(ys[q].map(|v| v as u32));
        let got = tex.texel_fetch_2d(xq, yq, Lane4::zero());
        for (c, got_c) in got.iter().enumerate() {
            for lane in 0..4 {
                let want = expected(xs[q][lane], ys[q][lane], c);
                assert_eq!(
                    got_c.to_f32s()[lane].to_bits(),
                    want.to_bits(),
                    "lane4 q{q} l{lane} c{c}"
                );
            }
        }
    }
}

/// 2D-array layers are selected independently and mip each layer on its own.
#[test]
pub(super) fn tex_2d_array_layer_selection_and_mipmaps() {
    let mut tex = Texture::new(TextureTarget::Tex2DArray);
    let mut data = [255u8, 0, 0, 255].repeat(4);
    data.extend([0u8, 255, 0, 255].repeat(4));
    tex.upload_3d(
        0,
        2,
        2,
        2,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&data),
        UnpackParams::default(),
    )
    .expect("array upload");
    assert_eq!(tex.level_depth(0, 0), 2);
    let state = nearest_state(WrapMode::ClampToEdge);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    let u = Lane16::splat_f32(0.5);
    let v = Lane16::splat_f32(0.5);
    for (layer, want) in [(0.0f32, [255u8, 0, 0, 255]), (1.0, [0, 255, 0, 255])] {
        let layer = Lane16::splat_f32(layer);
        let mut out = [Lane16::zero(); 4];
        bound.sample_2d_array_16(0, &u, &v, &layer, &Lane16::all_ones(), &mut out);
        let got = [
            out[0].0[0].to_f32s()[0],
            out[1].0[0].to_f32s()[0],
            out[2].0[0].to_f32s()[0],
            out[3].0[0].to_f32s()[0],
        ];
        assert_texel(got, want);
    }
    tex.generate_mipmaps();
    assert_eq!(tex.level_dims(0, 1), Some((1, 1)));
    assert_eq!(tex.level_depth(0, 1), 2);
    let mut out = [0u8; 4];
    assert!(tex.copy_layer_rgba8_flipped(1, 1, &mut out));
    assert_eq!(out, [0, 255, 0, 255], "each layer keeps its own color");
}

/// 3D sampling interpolates across `z` when the filter is `LINEAR`.
#[test]
pub(super) fn tex_3d_trilinear_z_interpolation() {
    let mut tex = Texture::new(TextureTarget::Tex3D);
    tex.upload_3d(
        0,
        1,
        1,
        2,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&[0, 0, 0, 255, 255, 255, 255, 255]),
        UnpackParams::default(),
    )
    .expect("3d upload");
    assert_eq!(tex.level_depth(0, 0), 2);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        wrap_r: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    assert_eq!(bound.texture_size_3d(0, 0), (1, 1, 2));
    let u = Lane16::splat_f32(0.5);
    let v = Lane16::splat_f32(0.5);
    let w = Lane16::splat_f32(0.5);
    let mut out = [Lane16::zero(); 4];
    bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
    assert!((out[0].0[0].to_f32s()[0] - 0.5).abs() < 1e-6);
    // Negative control: the nearest filter picks one plane, not the midpoint.
    let nearest = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        ..state
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, nearest));
    let mut out = [Lane16::zero(); 4];
    bound.sample_3d_16(0, &u, &v, &w, &Lane16::all_ones(), &mut out);
    let r = out[0].0[0].to_f32s()[0];
    assert!(r == 0.0 || r == 1.0, "nearest z = {r}");
}

/// `DEPTH_STENCIL`/`UNSIGNED_INT_24_8` uploads decode the packed 24:8 word.
#[test]
pub(super) fn depth24_stencil8_upload_decodes_depth() {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    let packed = ((0x80_0000u32) << 8) | 0xAB;
    tex.upload_2d_src(
        0,
        0,
        1,
        1,
        TexFormat::Depth24Stencil8,
        0x84F9,
        TexDataType::UnsignedInt248,
        Some(&packed.to_le_bytes()),
        UnpackParams::default(),
    )
    .expect("depth stencil upload");
    assert_eq!(tex.level_is_float(0, 0), Some(true));
    let mut out = [0.0f32; 1];
    assert!(tex.copy_level_depth_f32(0, 0, &mut out));
    assert!((out[0] - 0.5).abs() < 1e-6, "depth = {}", out[0]);
    assert!(TexFormat::Depth24Stencil8.is_depth());
}

/// Integer formats keep raw 32-bit lanes and out-of-range fetches read zero.
#[test]
pub(super) fn r32i_and_rgba8ui_texel_fetch_are_exact() {
    let mut signed = Texture::new(TextureTarget::Tex2D);
    signed
        .upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::R32I,
            0x8D94,
            TexDataType::Int,
            Some(&(-7i32).to_le_bytes()),
            UnpackParams::default(),
        )
        .expect("R32I upload");
    assert!(TexFormat::R32I.is_integer());
    let fetch = signed.texel_fetch_2d(Lane4::zero(), Lane4::zero(), Lane4::zero());
    assert_eq!(fetch[0].to_f32s()[0].to_bits(), (-7i32) as u32);
    assert_eq!(fetch[1].to_f32s()[0].to_bits(), 0);
    assert_eq!(fetch[3].to_f32s()[0].to_bits(), 1);
    let oob = signed.texel_fetch_2d(Lane4::splat_i32(4), Lane4::zero(), Lane4::zero());
    assert_eq!(oob[0].to_f32s()[0].to_bits(), 0);

    let mut unsigned = Texture::new(TextureTarget::Tex2D);
    unsigned
        .upload_2d_src(
            0,
            0,
            1,
            1,
            TexFormat::Rgba8Ui,
            0x8D99,
            TexDataType::UnsignedByte,
            Some(&[10, 20, 30, 40]),
            UnpackParams::default(),
        )
        .expect("RGBA8UI upload");
    let fetch = unsigned.texel_fetch_2d(Lane4::zero(), Lane4::zero(), Lane4::zero());
    assert_eq!(
        [
            fetch[0].to_f32s()[0].to_bits(),
            fetch[1].to_f32s()[0].to_bits(),
            fetch[2].to_f32s()[0].to_bits(),
            fetch[3].to_f32s()[0].to_bits(),
        ],
        [10, 20, 30, 40]
    );
}

/// Compact 8-bit integer levels store 4 B/texel and unpack exact signed raw lanes.
#[test]
pub(super) fn u8_integer_storage_unpacks_exact_signed_lanes() {
    let mut signed = Texture::new(TextureTarget::Tex2D);
    signed
        .upload_2d_src(
            0,
            0,
            4,
            1,
            TexFormat::R8I,
            0x8D94,
            TexDataType::Byte,
            Some(&[0x80, 0xFF, 0x00, 0x7F]),
            UnpackParams::default(),
        )
        .expect("R8I upload");
    assert_eq!(signed.level_bytes(0, 0), 4 * 4);
    let level = signed.test_level(0, 0).expect("R8I level");
    assert!(matches!(&level.data, TexelData::U8(_)));
    let mut out = [0.0f32; 4 * 4];
    assert!(signed.copy_level_rgba32f(0, 0, &mut out));
    for (i, want) in [-128i32, -1, 0, 127].into_iter().enumerate() {
        let px = &out[i * 4..i * 4 + 4];
        let got: Vec<u32> = px.iter().map(|v| v.to_bits()).collect();
        assert_eq!(got, vec![want as u32, 0, 0, 1], "R8I texel {i}");
    }
}

/// `UNPACK_SKIP_IMAGES` skips whole source images, not rows.
#[test]
pub(super) fn upload_3d_respects_skip_images_and_image_height() {
    let mut tex = Texture::new(TextureTarget::Tex3D);
    let data: Vec<u8> = (0..4u8).flat_map(|v| [v, v, v, 255]).collect();
    let unpack = UnpackParams {
        alignment: 1,
        image_height: 1,
        skip_images: 1,
        ..UnpackParams::default()
    };
    tex.upload_3d(
        0,
        1,
        1,
        2,
        TexFormat::Rgba8,
        0x1908,
        TexDataType::UnsignedByte,
        Some(&data),
        unpack,
    )
    .expect("skipped 3d upload");
    let mut first = [0u8; 4];
    let mut second = [0u8; 4];
    assert!(tex.copy_layer_rgba8_flipped(0, 0, &mut first));
    assert!(tex.copy_layer_rgba8_flipped(0, 1, &mut second));
    assert_eq!(first, [1, 1, 1, 255]);
    assert_eq!(second, [2, 2, 2, 255]);
}

/// Uploading one flipped layer round-trips and leaves the other layers untouched.
#[test]
pub(super) fn layer_flipped_upload_and_copy_round_trip() {
    let plane = plane_rgba8(2, 2);
    let mut tex = Texture::new(TextureTarget::Tex2DArray);
    tex.upload_layer_rgba8_flipped(0, 1, 2, 2, &plane);
    assert_eq!(tex.level_depth(0, 0), 2);
    let mut back = vec![0u8; plane.len()];
    assert!(tex.copy_layer_rgba8_flipped(0, 1, &mut back));
    assert_eq!(back, plane);
    let mut layer0 = vec![7u8; plane.len()];
    assert!(tex.copy_layer_rgba8_flipped(0, 0, &mut layer0));
    assert!(layer0.iter().all(|b| *b == 0), "untouched layer stays zero");
    // A short destination and an out-of-range layer fail without touching the buffer.
    let mut short = vec![9u8; plane.len() - 1];
    assert!(!tex.copy_layer_rgba8_flipped(0, 1, &mut short));
    assert!(short.iter().all(|b| *b == 9));
    assert!(!tex.copy_layer_rgba8_flipped(0, 2, &mut back));
}

/// `texelFetch` batches share loads for row/column reductions and stay bit-exact for
/// extreme, negative and out-of-range integer lanes on both U8 and F32 levels.
#[test]
pub(super) fn texel_fetch_2d_16_shares_row_loads_and_matches_extreme_lanes() {
    let mut f32_tex = Texture::new(TextureTarget::Tex2D);
    push_float_level(&mut f32_tex, 8, 8);
    let u8_tex = gradient(8, 8);
    // A uniform quad, a shared row pair, a shared texel, and extreme out-of-range lanes.
    let xs = [
        [3, 3, 3, 3],
        [2, 2, 5, 5],
        [0, -1, -1, 0],
        [i32::MIN, i32::MAX, -1, 8],
    ];
    let ys = [[4, 4, 4, 4], [1, 1, 6, 6], [0, -1, -1, 0], [0, 0, 0, 0]];
    // Huge and edge lanes, plus another in-range row share.
    let xs2 = [
        [7, 7, 7, 7],
        [1, 1, 6, 0],
        [8, 0, 3, 7],
        [i32::MAX, i32::MIN, i32::MAX - 1, i32::MIN + 1],
    ];
    let ys2 = [[7, 7, 7, 7], [2, 2, 6, 0], [0, 8, 0, 8], [0, 0, 0, 0]];
    let zero = Lane16::zero();
    for tex in [&u8_tex, &f32_tex] {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, SamplerState::default()));
        for (xs, ys) in [(&xs, &ys), (&xs2, &ys2)] {
            let (x, y) = (lanes16_i32(xs), lanes16_i32(ys));
            let mut out = [Lane16::splat_f32(9.0); 4];
            bound.texel_fetch_2d_16(0, &x, &y, &zero, &Lane16::all_ones(), &mut out);
            for q in 0..4 {
                let want = tex.texel_fetch_2d(x.0[q], y.0[q], Lane4::zero());
                for (c, channel) in want.iter().enumerate() {
                    assert_eq!(out[c].0[q].to_bits(), channel.to_bits(), "{xs:?} q{q} c{c}");
                }
            }
        }
        // Negative control: an out-of-range lane sharing texel 0 with an in-range lane
        // is still zeroed by the mask, so a shared load cannot leak its neighbour.
        let x = lanes16_i32(&[[0, -1, -1, 0]; 4]);
        let y = lanes16_i32(&[[0, -1, -1, 0]; 4]);
        let mut out = [Lane16::zero(); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &zero, &Lane16::all_ones(), &mut out);
        let want = tex.texel_fetch_2d(x.0[0], y.0[0], Lane4::zero());
        for (c, channel) in want.iter().enumerate() {
            assert_eq!(
                out[c].0[0].to_bits(),
                channel.to_bits(),
                "shared texel 0 c{c}"
            );
        }
        assert_eq!(
            out[0].0[0].to_f32s()[1],
            0.0,
            "out-of-range lane stays zero"
        );
    }
}

/// Per-quad scalar `textureGrad` reference: gradient LOD then the scalar explicit-LOD sample.
#[allow(clippy::too_many_arguments)]
fn scalar_2d_grad_quad(
    bound: &BoundSamplers<'_>,
    tex: &Texture,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    du_dx: Lane4,
    dv_dx: Lane4,
    du_dy: Lane4,
    dv_dy: Lane4,
) -> [Lane4; 4] {
    let (w, h) = tex.sampled_base_dims(0, state);
    let wf = Lane4::splat_f32(w as f32);
    let hf = Lane4::splat_f32(h as f32);
    let zero = Lane4::zero();
    let ux = du_dx.mul(wf);
    let vx = dv_dx.mul(hf);
    let uy = du_dy.mul(wf);
    let vy = dv_dy.mul(hf);
    let r = ux.mul(ux).add(vx.mul(vx)).max(uy.mul(uy).add(vy.mul(vy)));
    let valid = r.sub(r).eq(zero).and(r.ge(zero));
    let r = Lane4::select(valid, r, zero);
    let lod = r
        .max(Lane4::splat_f32(f32::MIN_POSITIVE))
        .log2()
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias));
    bound.sample_2d_lod(0, u, v, lod)
}

/// Per-quad scalar cube implicit sample: analytic LOD through the per-lane reference.
fn scalar_cube_implicit_quad(
    tex: &Texture,
    state: &SamplerState,
    x: Lane4,
    y: Lane4,
    z: Lane4,
) -> [Lane4; 4] {
    let (w, h) = tex.sampled_base_dims(0, state);
    let (faces, ss, ts) = cube_face_lanes(x, y, z);
    let ls = if state.mip_filter == MipFilterMode::None && state.min_filter == state.mag_filter {
        [0.0; 4]
    } else {
        cube_implicit_lod_quad(state, w, h, x, y, z).to_f32s()
    };
    sample_cube_lod_from_lanes(tex, state, faces, ss, ts, ls)
}

/// Nearest-mip 2D batches keep mixed `lod == 0` lanes on level 0 when both filters are
/// Nearest, retry divergent multi-quad batches per quad, and stay bit-exact with scalar.
#[test]
pub(super) fn nearest_lod_zero_straddle_and_quad_retry_match_scalar() {
    let tex = upload_u8_chain(&[8, 4, 2]);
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
    let straddle = Lane4::from_f32s(-0.25, 0.1, 0.35, -0.05);
    let straddle16 = Lane16([straddle; 4]);
    let nearest = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let (levels, _) = tex.level_window(0, &nearest).expect("mip window");
    let max = levels.len() - 1;
    assert_eq!(
        lod_quad_plan(straddle, MipFilterMode::Nearest, &nearest, max),
        Some((false, 0, 0))
    );
    assert_eq!(
        lod_quad_plan(straddle, MipFilterMode::None, &nearest, max),
        Some((false, 0, 0))
    );
    let mut tmp = [Lane16::zero(); 4];
    assert!(sample_2d_lod_pot_16(
        levels,
        &nearest,
        &u,
        &v,
        &straddle16,
        0xF,
        &mut tmp
    ));
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, nearest));
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_lod_16(0, &u, &v, &straddle16, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_2d_lod(0, u.0[q], v.0[q], straddle16.0[q]),
        "nearest straddle lod 0",
    );
    let none_state = SamplerState {
        mip_filter: MipFilterMode::None,
        ..nearest
    };
    let mut none_bound = BoundSamplers::new();
    assert!(none_bound.bind(0, &tex, none_state));
    let mut batch = [Lane16::zero(); 4];
    none_bound.sample_2d_lod_16(0, &u, &v, &straddle16, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| none_bound.sample_2d_lod(0, u.0[q], v.0[q], straddle16.0[q]),
        "nearest mip-none straddle lod 0",
    );
    // Matching Linear filters also plan level 0 on `lod == 0` straddles for non-Linear mips.
    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let (linear_levels, _) = tex.level_window(0, &linear).expect("mip window");
    let linear_max = linear_levels.len() - 1;
    assert_eq!(
        lod_quad_plan(straddle, MipFilterMode::Nearest, &linear, linear_max),
        Some((false, 0, 0))
    );
    assert_eq!(
        lod_quad_plan(straddle, MipFilterMode::None, &linear, linear_max),
        Some((false, 0, 0))
    );
    assert_eq!(
        lod_quad_plan(straddle, MipFilterMode::Linear, &linear, linear_max),
        None
    );
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, linear));
    let lod = Lane16([
        Lane4::splat_f32(0.2),
        Lane4::splat_f32(1.2),
        Lane4::splat_f32(2.2),
        Lane4::from_f32s(0.2, 1.8, 0.2, 1.8),
    ]);
    assert!(!sample_2d_lod_pot_16(
        linear_levels,
        &linear,
        &u,
        &v,
        &lod,
        0xF,
        &mut tmp
    ));
    for q in 0..4 {
        let bit = 1u8 << q;
        let fast = sample_2d_lod_pot_16(linear_levels, &linear, &u, &v, &lod, bit, &mut tmp);
        assert_eq!(fast, q != 3, "quad {q} single-quad fast-path eligibility");
    }
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_lod_16(0, &u, &v, &lod, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
        "nearest multi-quad retry",
    );
    let partial = Lane16([
        Lane4::all_ones(),
        Lane4::zero(),
        Lane4::all_ones(),
        Lane4::zero(),
    ]);
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_lod_16(0, &u, &v, &lod, &partial, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &partial,
        |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod.0[q]),
        "partial retry",
    );
    let mut batch = [Lane16::zero(); 4];
    bound.sample_2d_lod_16(0, &u, &v, &straddle16, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_2d_lod(0, u.0[q], v.0[q], straddle16.0[q]),
        "linear straddle stays scalar",
    );
}

/// Nearest-mip gradient batches with matching filters fold a quad straddling `lod == 0`
/// into level 0 and stay bit-exact with the per-quad scalar gradient reference.
#[test]
pub(super) fn nearest_grad_lod_zero_straddle_matches_scalar() {
    let tex = upload_u8_chain(&[8, 4, 2]);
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
    // Target LODs `[-0.25, 0.1, 0.35, -0.05]` straddle 0 while all stay under 0.5.
    let target = [-0.25f32, 0.1, 0.35, -0.05];
    let grad = target.map(|lod| 2.0f32.powf(lod) / 8.0);
    let du_dx = lanes16(&[grad; 4]);
    let zero = Lane16::zero();
    let (w, _) = tex.sampled_base_dims(0, &SamplerState::default());
    let scaled = du_dx.0[0].mul(Lane4::splat_f32(w as f32));
    let r = scaled.mul(scaled).max(Lane4::splat_f32(f32::MIN_POSITIVE));
    let lods = r.log2().mul(Lane4::splat_f32(0.5)).to_f32s();
    assert!(
        lods.iter().any(|&v| v <= 0.0) && lods.iter().any(|&v| v > 0.0 && v < 0.5),
        "{lods:?}"
    );
    for (min_filter, mag_filter) in [
        (FilterMode::Nearest, FilterMode::Nearest),
        (FilterMode::Linear, FilterMode::Linear),
        (FilterMode::Nearest, FilterMode::Linear),
        (FilterMode::Linear, FilterMode::Nearest),
    ] {
        let state = SamplerState {
            min_filter,
            mag_filter,
            mip_filter: MipFilterMode::Nearest,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut batch = [Lane16::zero(); 4];
        bound.sample_2d_grad_16(0, &u, &v, &du_dx, &zero, &zero, &zero, &active, &mut batch);
        assert_batch_matches_quads(
            &batch,
            &active,
            |q| {
                scalar_2d_grad_quad(
                    &bound, &tex, &state, u.0[q], v.0[q], du_dx.0[q], zero.0[q], zero.0[q],
                    zero.0[q],
                )
            },
            &format!("grad straddle {min_filter:?}/{mag_filter:?}"),
        );
    }
}

/// Negative control: differing min/mag filters keep mixed `lod == 0` quads on the
/// per-lane path and match scalar filter selection bit for bit.
#[test]
pub(super) fn mixed_filter_lod_zero_straddle_matches_scalar() {
    let tex = upload_u8_chain(&[8, 4, 2]);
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
    let straddle = Lane16([Lane4::from_f32s(-0.25, 0.1, 0.35, -0.05); 4]);
    for (min_filter, mag_filter) in [
        (FilterMode::Nearest, FilterMode::Linear),
        (FilterMode::Linear, FilterMode::Nearest),
    ] {
        for mip in [MipFilterMode::Nearest, MipFilterMode::None] {
            let state = SamplerState {
                min_filter,
                mag_filter,
                mip_filter: mip,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let (levels, _) = tex.level_window(0, &state).expect("mip window");
            let max = levels.len() - 1;
            assert_eq!(lod_quad_plan(straddle.0[0], mip, &state, max), None);
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let mut batch = [Lane16::zero(); 4];
            bound.sample_2d_lod_16(0, &u, &v, &straddle, &active, &mut batch);
            assert_batch_matches_quads(
                &batch,
                &active,
                |q| bound.sample_2d_lod(0, u.0[q], v.0[q], straddle.0[q]),
                &format!("mixed filter {min_filter:?}/{mag_filter:?} {mip:?}"),
            );
        }
    }
    let equal_linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        ..SamplerState::default()
    };
    let max = tex
        .level_window(0, &equal_linear)
        .expect("mip window")
        .0
        .len()
        - 1;
    assert_eq!(
        lod_quad_plan(straddle.0[0], MipFilterMode::Linear, &equal_linear, max),
        None
    );
}

/// Nearest-mip cube implicit batches take level 0 for sub-half-level and `lod == 0`
/// straddling quads with matching filters and stay bit-exact with scalar `sample_cube`.
#[test]
pub(super) fn cube_nearest_implicit_sub_half_lod_matches_scalar() {
    let tex = mipmapped_cube(8);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let active = Lane16::all_ones();
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    // +X face interior: dx step 0.3 gives rho_sq = (8 / 2 * 0.3)^2 = 1.44, lod ~= 0.263.
    let (ux, uy, uz) = face_quad(0, 0.0, 0.1, 0.3, 0.0);
    let (x, y, z) = (lanes16(&[ux; 4]), lanes16(&[uy; 4]), lanes16(&[uz; 4]));
    let lods = cube_implicit_lod_quad(&state, 8, 8, x.0[0], y.0[0], z.0[0]).to_f32s();
    assert!(lods.iter().all(|&v| v > 0.0 && v < 0.45), "{lods:?}");
    let mut batch = [Lane16::zero(); 4];
    bound.sample_cube_16(0, &x, &y, &z, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_cube(0, x.0[q], y.0[q], z.0[q]),
        "cube sub-half implicit",
    );
    for q in 0..4 {
        let want = scalar_cube_implicit_quad(&tex, &state, x.0[q], y.0[q], z.0[q]);
        for c in 0..4 {
            let (g, w) = (batch[c].0[q].to_f32s(), want[c].to_f32s());
            for l in 0..4 {
                assert_close(g[l], w[l], FIXED_STEP, &format!("sub-half q{q} c{c} l{l}"));
            }
        }
    }
    // Two lanes stay positive under 0.5 and two magnify below lod 0 on the same quad.
    let bx = [1.0f32; 4];
    let by = [0.0f32, 0.3, 0.0, 0.1];
    let bz = [0.1f32; 4];
    let (bx, by, bz) = (lanes16(&[bx; 4]), lanes16(&[by; 4]), lanes16(&[bz; 4]));
    let slods = cube_implicit_lod_quad(&state, 8, 8, bx.0[0], by.0[0], bz.0[0]).to_f32s();
    assert!(
        slods.iter().any(|&v| v <= 0.0) && slods.iter().any(|&v| v > 0.0 && v < 0.5),
        "{slods:?}"
    );
    let mut batch = [Lane16::zero(); 4];
    bound.sample_cube_16(0, &bx, &by, &bz, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| bound.sample_cube(0, bx.0[q], by.0[q], bz.0[q]),
        "cube straddle implicit",
    );
    for q in 0..4 {
        let want = scalar_cube_implicit_quad(&tex, &state, bx.0[q], by.0[q], bz.0[q]);
        for c in 0..4 {
            let (g, w) = (batch[c].0[q].to_f32s(), want[c].to_f32s());
            for l in 0..4 {
                assert_close(g[l], w[l], FIXED_STEP, &format!("straddle q{q} c{c} l{l}"));
            }
        }
    }
    let mut tmp = [Lane16::zero(); 4];
    assert!(
        super::super::cube_face16::CUBE_FACE16_BATCH[1](
            &tex, &state, &bx, &by, &bz, None, 0x1, &mut tmp
        ),
        "straddling single quad must take the implicit batch fast path"
    );
}

/// Nearest-mip cube explicit-LOD batches accept a mixed `lod == 0` quad when both
/// filters match, and keep differing filters on the scalar per-lane path.
#[test]
pub(super) fn cube_nearest_lod_zero_straddle_matches_scalar() {
    let tex = mipmapped_cube(8);
    let active = Lane16::all_ones();
    let (ux, uy, uz) = face_quad(0, 0.0, 0.1, 0.3, 0.0);
    let (x, y, z) = (lanes16(&[ux; 4]), lanes16(&[uy; 4]), lanes16(&[uz; 4]));
    let lod = Lane16([
        Lane4::from_f32s(-0.25, 0.1, 0.35, -0.05),
        Lane4::from_f32s(-0.4, 0.2, 0.45, f32::NAN),
        Lane4::splat_f32(1.2),
        Lane4::from_f32s(0.2, 1.8, 0.2, 1.8),
    ]);
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, state));
    let mut batch = [Lane16::zero(); 4];
    bound.sample_cube_lod_16(0, &x, &y, &z, &lod, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| tex.sample_cube_lod(&state, x.0[q], y.0[q], z.0[q], lod.0[q]),
        "cube nearest lod straddle",
    );
    let lod0 = Lane16([lod.0[0], Lane4::zero(), Lane4::zero(), Lane4::zero()]);
    let mut tmp = [Lane16::zero(); 4];
    assert!(
        super::super::cube_face16::CUBE_FACE16_BATCH[3](
            &tex,
            &state,
            &x,
            &y,
            &z,
            Some(&lod0),
            0x1,
            &mut tmp
        ),
        "mixed lod == 0 cube quad must take the explicit-LOD fast path"
    );
    // Negative control: differing min/mag filters keep the mixed quad per-lane.
    let mixed_state = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Linear,
        ..state
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, mixed_state));
    let mut batch = [Lane16::zero(); 4];
    bound.sample_cube_lod_16(0, &x, &y, &z, &lod, &active, &mut batch);
    assert_batch_matches_quads(
        &batch,
        &active,
        |q| tex.sample_cube_lod(&mixed_state, x.0[q], y.0[q], z.0[q], lod.0[q]),
        "cube nearest lod mixed filters",
    );
    let mut tmp = [Lane16::zero(); 4];
    assert!(
        !super::super::cube_face16::CUBE_FACE16_BATCH[3](
            &tex,
            &mixed_state,
            &x,
            &y,
            &z,
            Some(&lod0),
            0x1,
            &mut tmp
        ),
        "differing filters must reject the mixed cube LOD quad"
    );
}

/// The exponent-field nearest-mip helpers match `round_nonneg(0.5 * log2(rho_sq) + bias)`.
#[test]
pub(super) fn nearest_mip_level_helpers_follow_ieee_exponent_identity() {
    let cases = [
        (0.0f32, 0usize),
        (-1.0, 0),
        (f32::from_bits(1), 0),
        (f32::NAN, 0),
        (f32::MIN_POSITIVE, 0),
        (1.0, 0),
        (f32::from_bits(0x3FFF_FFFF), 0),
        (2.0, 1),
        (f32::from_bits(0x40FF_FFFF), 1),
        (8.0, 2),
        (f32::from_bits(0x41FF_FFFF), 2),
        (32.0, 3),
    ];
    for (rho_sq, want) in cases {
        assert_eq!(
            nearest_mip_level_from_rho_sq(rho_sq, 126, 7),
            want,
            "scalar rho_sq={rho_sq:?}"
        );
        assert_eq!(
            nearest_mip_levels_lane4(Lane4::splat_f32(rho_sq), 126, 7),
            [want as u8; 4],
            "lane4 rho_sq={rho_sq:?}"
        );
    }
    // Integer biases shift the exponent offset: -1 -> 128, +1 -> 124.
    let biased = [
        (
            f32::from_bits(0x40FF_FFFF),
            128,
            0usize,
            "7.9999995 bias -1 L0",
        ),
        (8.0, 128, 1, "8.0 bias -1 L1"),
        (f32::from_bits(0x41FF_FFFF), 128, 1, "31.999998 bias -1 L1"),
        (32.0, 128, 2, "32.0 bias -1 L2"),
        (0.25, 124, 0, "0.25 bias +1 L0"),
        (0.5, 124, 1, "0.5 bias +1 L1"),
    ];
    for (rho_sq, exp_offset, want, label) in biased {
        assert_eq!(
            nearest_mip_level_from_rho_sq(rho_sq, exp_offset, 7),
            want,
            "{label} scalar"
        );
        assert_eq!(
            nearest_mip_levels_lane4(Lane4::splat_f32(rho_sq), exp_offset, 7),
            [want as u8; 4],
            "{label} lane4"
        );
    }
    let mixed = Lane4::from_f32s(1.0, 2.0, 8.0, 32.0);
    assert_eq!(nearest_mip_levels_lane4(mixed, 126, 7), [0, 1, 2, 3]);
    // Infinite rho clamps to the last level, exactly like the scalar exponent clamp.
    assert_eq!(nearest_mip_level_from_rho_sq(f32::INFINITY, 126, 7), 7);
    assert_eq!(
        nearest_mip_levels_lane4(Lane4::splat_f32(f32::INFINITY), 126, 7),
        [7; 4]
    );
    assert_eq!(nearest_mip_level_from_rho_sq(f32::INFINITY, 126, 0), 0);
    assert_eq!(
        nearest_mip_levels_lane4(Lane4::splat_f32(f32::from_bits(0x41FF_FFFF)), 126, 1),
        [1; 4]
    );
    assert_eq!(nearest_mip_level_from_rho_sq(f32::NEG_INFINITY, 126, 5), 0);
    // Infinite rho at the most negative bias saturates at 32 before the `max` clamp.
    assert_eq!(nearest_mip_level_from_rho_sq(f32::INFINITY, 190, 7), 7);
}

/// `nearest_mip_exp_offset` accepts integer biases in `[-32, 32]` and rejects the rest.
#[test]
pub(super) fn nearest_mip_exp_offset_covers_integer_biases_and_negative_controls() {
    let base = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        ..SamplerState::default()
    };
    for (bias, want) in [
        (-32.0f32, Some(190)),
        (-1.0, Some(128)),
        (-0.0, Some(126)),
        (0.0, Some(126)),
        (1.0, Some(124)),
        (32.0, Some(62)),
    ] {
        let state = SamplerState {
            lod_bias: bias,
            ..base
        };
        assert_eq!(nearest_mip_exp_offset(&state, 2), want, "bias={bias:?}");
    }
    let controls = [
        ("fractional negative", -0.5f32),
        ("fractional positive", 0.5),
        ("above range", 33.0),
        ("below range", -33.0),
        ("NaN", f32::NAN),
        ("infinite", f32::INFINITY),
    ];
    for (label, bias) in controls {
        let state = SamplerState {
            lod_bias: bias,
            ..base
        };
        assert_eq!(nearest_mip_exp_offset(&state, 2), None, "{label}");
    }
    let ineligible = [
        (
            "mixed filters",
            SamplerState {
                mag_filter: FilterMode::Nearest,
                ..base
            },
        ),
        (
            "linear mip",
            SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..base
            },
        ),
        (
            "min_lod",
            SamplerState {
                min_lod: 0.5,
                ..base
            },
        ),
        (
            "max_lod",
            SamplerState {
                max_lod: 1.0,
                ..base
            },
        ),
    ];
    for (label, state) in ineligible {
        assert_eq!(nearest_mip_exp_offset(&state, 2), None, "{label}");
    }
    assert_eq!(nearest_mip_exp_offset(&base, 2), Some(126));
}

/// Nearest-mip implicit 2D batches select levels by exponent identity and match scalar.
#[test]
pub(super) fn nearest_implicit_2d_batch_matches_scalar_and_keeps_log2_controls() {
    let tex = upload_u8_chain(&[8, 4, 2]);
    let active = Lane16::all_ones();
    let fast = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let quad = |s: f32| ([0.25f32, 0.25 + s, 0.25, 0.25 + s], [0.375f32; 4]);
    let batch_for = |steps: [f32; 4]| {
        let us: [[f32; 4]; 4] = core::array::from_fn(|q| quad(steps[q]).0);
        let vs: [[f32; 4]; 4] = core::array::from_fn(|q| quad(steps[q]).1);
        (lanes16(&us), lanes16(&vs))
    };
    let batches = [
        ("uniform L1", [0.25f32; 4]),
        ("uniform L2", [0.5; 4]),
        ("mixed", [0.125, 0.25, 0.5, 0.25]),
    ];
    for (label, steps) in batches {
        let (u, v) = batch_for(steps);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, fast));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut got);
        assert_batch_matches_quads(&got, &active, |q| bound.sample_2d(0, u.0[q], v.0[q]), label);
    }
    // Negative controls: each one keeps the sampler on the old log2 path and matches scalar.
    let controls = [
        (
            "fractional lod_bias",
            SamplerState {
                lod_bias: -0.5,
                ..fast
            },
        ),
        (
            "large lod_bias",
            SamplerState {
                lod_bias: 33.0,
                ..fast
            },
        ),
        (
            "mixed filters",
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Linear,
                ..fast
            },
        ),
        (
            "linear mip",
            SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..fast
            },
        ),
        (
            "min_lod",
            SamplerState {
                min_lod: 0.5,
                ..fast
            },
        ),
        (
            "max_lod",
            SamplerState {
                max_lod: 1.0,
                ..fast
            },
        ),
    ];
    let (u, v) = batch_for([0.125, 0.25, 0.5, 0.25]);
    for (label, state) in controls {
        assert!(nearest_mip_exp_offset(&state, 2).is_none(), "{label}");
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_16(0, &u, &v, &active, &mut got);
        assert_batch_matches_quads(&got, &active, |q| bound.sample_2d(0, u.0[q], v.0[q]), label);
    }
    // Integer biased fast path: exact exponent boundaries for coarse VRS (-1) and (+1).
    let biased_cases = [
        (
            "bias -1 7.9999995 L0",
            -1.0f32,
            0x3E7F_FFFFu32,
            0x3E80_0000u32,
            0x40FF_FFFFu32,
            0usize,
        ),
        (
            "bias -1 8.0 L1",
            -1.0,
            0x3E80_0000,
            0x3E80_0000,
            0x4100_0000,
            1,
        ),
        (
            "bias -1 31.999998 L1",
            -1.0,
            0x3EFF_FFFF,
            0x3F00_0000,
            0x41FF_FFFF,
            1,
        ),
        (
            "bias -1 32.0 L2",
            -1.0,
            0x3F00_0000,
            0x3F00_0000,
            0x4200_0000,
            2,
        ),
        ("bias +1 0.25 L0", 1.0, 0x3D80_0000, 0, 0x3E80_0000, 0),
        (
            "bias +1 0.5 L1",
            1.0,
            0x3D80_0000,
            0x3D80_0000,
            0x3F00_0000,
            1,
        ),
    ];
    for (label, bias, su_bits, sv_bits, rho_bits, want) in biased_cases {
        let (su, sv) = (f32::from_bits(su_bits), f32::from_bits(sv_bits));
        let state = SamplerState {
            lod_bias: bias,
            ..fast
        };
        let exp_offset = nearest_mip_exp_offset(&state, 2).expect("integer bias");
        assert_eq!(exp_offset, 126 - 2 * (bias as i32), "{label}");
        let uq = Lane4::from_f32s(0.0, su, 0.0, su);
        let vq = Lane4::from_f32s(0.0, sv, 0.0, sv);
        let rho = quad_rho_sq(uq, vq, 8, 8);
        assert_eq!(rho.to_bits(), rho_bits, "{label} rho");
        assert_eq!(
            nearest_mip_level_from_rho_sq(rho, exp_offset, 2),
            want,
            "{label} level"
        );
        let u16 = Lane16([uq; 4]);
        let v16 = Lane16([vq; 4]);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, fast));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_16_biased(0, &u16, &v16, &active, &mut got, bias);
        assert_batch_matches_quads(&got, &active, |_| tex.sample_2d(&state, uq, vq), label);
    }
}

/// Nearest-mip gradient batches use exponent levels and keep straddling quads scalar-exact.
#[test]
pub(super) fn nearest_grad_16_batch_matches_scalar_and_keeps_log2_controls() {
    let tex = upload_u8_chain(&[8, 4, 2]);
    let active = Lane16::all_ones();
    let zero = Lane16::zero();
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
    let fast = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let check = |label: &str, state: SamplerState, du_dx: &Lane16| {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_grad_16(0, &u, &v, du_dx, &zero, &zero, &zero, &active, &mut got);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| {
                scalar_2d_grad_quad(
                    &bound, &tex, &state, u.0[q], v.0[q], du_dx.0[q], zero.0[q], zero.0[q],
                    zero.0[q],
                )
            },
            label,
        );
    };
    check("uniform L1", fast, &lanes16(&[[0.25f32; 4]; 4]));
    check("uniform L2", fast, &lanes16(&[[0.5f32; 4]; 4]));
    check(
        "mixed",
        fast,
        &lanes16(&[[0.125f32; 4], [0.25; 4], [0.5; 4], [0.25; 4]]),
    );
    let straddle = lanes16(&[[0.25f32, 0.25, 0.5, 0.5], [0.25; 4], [0.25; 4], [0.25; 4]]);
    check("straddle", fast, &straddle);
    let controls = [
        (
            "fractional lod_bias",
            SamplerState {
                lod_bias: -0.5,
                ..fast
            },
        ),
        (
            "large lod_bias",
            SamplerState {
                lod_bias: 33.0,
                ..fast
            },
        ),
        (
            "mixed filters",
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Linear,
                ..fast
            },
        ),
        (
            "linear mip",
            SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..fast
            },
        ),
        (
            "min_lod",
            SamplerState {
                min_lod: 0.5,
                ..fast
            },
        ),
        (
            "max_lod",
            SamplerState {
                max_lod: 1.0,
                ..fast
            },
        ),
    ];
    for (label, state) in controls {
        assert!(nearest_mip_exp_offset(&state, 2).is_none(), "{label}");
        check(label, state, &straddle);
    }
    let state_minus = SamplerState {
        lod_bias: -1.0,
        ..fast
    };
    let state_plus = SamplerState {
        lod_bias: 1.0,
        ..fast
    };
    assert_eq!(nearest_mip_exp_offset(&state_minus, 2), Some(128));
    assert_eq!(nearest_mip_exp_offset(&state_plus, 2), Some(124));
    let grad_with = |label: &str, state: SamplerState, du_dx: &Lane16, dv_dx: &Lane16| {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_grad_16(0, &u, &v, du_dx, &zero, dv_dx, &zero, &active, &mut got);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| {
                scalar_2d_grad_quad(
                    &bound, &tex, &state, u.0[q], v.0[q], du_dx.0[q], dv_dx.0[q], zero.0[q],
                    zero.0[q],
                )
            },
            label,
        );
    };
    let steps = |su: f32, sv: f32| (lanes16(&[[su; 4]; 4]), lanes16(&[[sv; 4]; 4]));
    let (ddx, dvx) = steps(0.25, 0.25);
    grad_with("bias -1 L1", state_minus, &ddx, &dvx);
    let (ddx, dvx) = steps(0.5, 0.5);
    grad_with("bias -1 L2", state_minus, &ddx, &dvx);
    let (ddx, dvx) = steps(0.0625, 0.0);
    grad_with("bias +1 L0", state_plus, &ddx, &dvx);
    let (ddx, dvx) = steps(0.0625, 0.0625);
    grad_with("bias +1 L1", state_plus, &ddx, &dvx);
    // Exact exponent boundaries select the expected level; the scalar log2 reference
    // rounds these half-integer LODs up, so compare against explicit level sampling.
    let check_level = |label: &str, state: SamplerState, su: f32, sv: f32, want: usize| {
        let rho = quad_rho_sq(
            Lane4::from_f32s(0.0, su, 0.0, su),
            Lane4::from_f32s(0.0, sv, 0.0, sv),
            8,
            8,
        );
        let exp_offset = nearest_mip_exp_offset(&state, 2).expect("integer bias");
        assert_eq!(
            nearest_mip_level_from_rho_sq(rho, exp_offset, 2),
            want,
            "{label} rho={rho:?}"
        );
        let (ddx, dvx) = steps(su, sv);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut got = [Lane16::zero(); 4];
        bound.sample_2d_grad_16(0, &u, &v, &ddx, &zero, &dvx, &zero, &active, &mut got);
        let lod = Lane4::splat_f32(want as f32);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| bound.sample_2d_lod(0, u.0[q], v.0[q], lod),
            label,
        );
    };
    let b = f32::from_bits;
    check_level(
        "bias -1 7.9999995 L0",
        state_minus,
        b(0x3E7F_FFFF),
        b(0x3E80_0000),
        0,
    );
    check_level("bias -1 8.0 L1", state_minus, 0.25, 0.25, 1);
    check_level("bias -1 31.999998 L1", state_minus, b(0x3EFF_FFFF), 0.5, 1);
    check_level("bias -1 32.0 L2", state_minus, 0.5, 0.5, 2);
    check_level("bias +1 0.25 L0", state_plus, 0.0625, 0.0, 0);
    check_level("bias +1 0.5 L1", state_plus, 0.0625, 0.0625, 1);
}

/// Nearest-mip implicit cube batches select levels by exponent identity and match scalar.
#[test]
pub(super) fn nearest_implicit_cube_batch_matches_scalar_and_keeps_log2_controls() {
    let tex = mipmapped_cube(16);
    let active = Lane16::all_ones();
    let fast = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let face0_step = |step: f32| face_quad(0, -step * 0.5, 0.0, step, 0.0);
    let pack = |quads: [([f32; 4], [f32; 4], [f32; 4]); 4]| {
        let xs: [[f32; 4]; 4] = core::array::from_fn(|q| quads[q].0);
        let ys: [[f32; 4]; 4] = core::array::from_fn(|q| quads[q].1);
        let zs: [[f32; 4]; 4] = core::array::from_fn(|q| quads[q].2);
        (lanes16(&xs), lanes16(&ys), lanes16(&zs))
    };
    let uniform_l1 = face0_step(0.25);
    let uniform_l2 = face0_step(0.5);
    let mixed = pack([face0_step(0.125), uniform_l1, uniform_l2, uniform_l1]);
    let uniform_batches = [
        ("uniform L1", pack([uniform_l1; 4])),
        ("uniform L2", pack([uniform_l2; 4])),
        ("mixed", mixed),
    ];
    let check = |label: &str, state: SamplerState, batch: &(Lane16, Lane16, Lane16)| {
        let (x, y, z) = batch;
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let mut got = [Lane16::zero(); 4];
        bound.sample_cube_16(0, x, y, z, &active, &mut got);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| bound.sample_cube(0, x.0[q], y.0[q], z.0[q]),
            label,
        );
    };
    for (label, batch) in uniform_batches {
        check(label, fast, &batch);
    }
    // Straddling quad: lanes 0/1 stay at L1 while lanes 2/3 reach L2.
    let straddle_quad = ([1.0f32; 4], [0.0f32, 0.25, 0.0, 0.5], [0.0f32; 4]);
    let straddle = pack([straddle_quad, uniform_l1, uniform_l1, uniform_l1]);
    check("straddle", fast, &straddle);
    let controls = [
        (
            "fractional lod_bias",
            SamplerState {
                lod_bias: -0.5,
                ..fast
            },
        ),
        (
            "large lod_bias",
            SamplerState {
                lod_bias: 33.0,
                ..fast
            },
        ),
        (
            "mixed filters",
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Linear,
                ..fast
            },
        ),
        (
            "linear mip",
            SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..fast
            },
        ),
        (
            "min_lod",
            SamplerState {
                min_lod: 0.5,
                ..fast
            },
        ),
        (
            "max_lod",
            SamplerState {
                max_lod: 1.0,
                ..fast
            },
        ),
    ];
    for (label, state) in controls {
        assert!(nearest_mip_exp_offset(&state, 2).is_none(), "{label}");
        check(label, state, &mixed);
        check(label, state, &straddle);
    }
    // Integer biased fast path: exact exponent boundaries for coarse VRS (-1) and (+1).
    let biased_quad = |sy: f32, sz: f32| {
        let x = [1.0f32; 4];
        let y = [0.0f32, sy, 0.0, sy];
        let z = [0.0f32, sz, 0.0, sz];
        (x, y, z)
    };
    let lane4 = |a: [f32; 4]| Lane4::from_f32s(a[0], a[1], a[2], a[3]);
    let biased_cases = [
        (
            "cube bias -1 7.9999995 L0",
            -1.0f32,
            0x3E80_0000u32,
            0x3E7F_FFFFu32,
            0x40FF_FFFFu32,
            0usize,
        ),
        (
            "cube bias -1 8.0 L1",
            -1.0,
            0x3E80_0000,
            0x3E80_0000,
            0x4100_0000,
            1,
        ),
        (
            "cube bias -1 31.999998 L1",
            -1.0,
            0x3F00_0000,
            0x3EFF_FFFF,
            0x41FF_FFFF,
            1,
        ),
        (
            "cube bias -1 32.0 L2",
            -1.0,
            0x3F00_0000,
            0x3F00_0000,
            0x4200_0000,
            2,
        ),
        ("cube bias +1 0.25 L0", 1.0, 0, 0x3D80_0000, 0x3E80_0000, 0),
        (
            "cube bias +1 0.5 L1",
            1.0,
            0x3D80_0000,
            0x3D80_0000,
            0x3F00_0000,
            1,
        ),
    ];
    for (label, bias, sy_bits, sz_bits, rho_bits, want) in biased_cases {
        let (sy, sz) = (f32::from_bits(sy_bits), f32::from_bits(sz_bits));
        let state = SamplerState {
            lod_bias: bias,
            ..fast
        };
        let exp_offset = nearest_mip_exp_offset(&state, 2).expect("integer bias");
        assert_eq!(exp_offset, 126 - 2 * (bias as i32), "{label}");
        let quad = biased_quad(sy, sz);
        let rho =
            cube_face_analytic_rho_sq_quad(0, 16, 16, lane4(quad.0), lane4(quad.1), lane4(quad.2));
        assert_eq!(rho.to_bits(), [rho_bits; 4], "{label} rho");
        assert_eq!(
            nearest_mip_level_from_rho_sq(f32::from_bits(rho_bits), exp_offset, 2),
            want,
            "{label} level"
        );
        let (x, y, z) = pack([quad; 4]);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, fast));
        let mut got = [Lane16::zero(); 4];
        bound.sample_cube_16_biased(0, &x, &y, &z, &active, &mut got, bias);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| tex.sample_cube(&state, x.0[q], y.0[q], z.0[q]),
            label,
        );
        let lod = Lane4::splat_f32(want as f32);
        assert_batch_matches_quads(
            &got,
            &active,
            |q| tex.sample_cube_lod(&state, x.0[q], y.0[q], z.0[q], lod),
            label,
        );
    }
}
