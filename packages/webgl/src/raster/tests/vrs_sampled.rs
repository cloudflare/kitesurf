// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

pub(super) fn vrs_test_tri(inv_w: [f32; 3], z: [f32; 3]) -> PreparedTri {
    PreparedTri {
        pos: [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
        z,
        inv_w,
        inv_area: 1.0,
        depth_bias: 0.0,
        min: [0, 0],
        max: [32, 32],
        front_facing: true,
        inv_inv_w: tri_affine_inv_inv_w(inv_w),
        vary_base: 0,
    }
}

/// Scalar reference for one 2x2 VRS quad centre, matching the pre-staging formula.
pub(super) fn vrs_scalar_center(
    tri: &PreparedTri,
    w1: Lane4,
    w2: Lane4,
    src: &[f32],
) -> (Vec<f32>, f32) {
    let w1s = w1.to_f32s();
    let w2s = w2.to_f32s();
    let c1 = (w1s[0] + w1s[1] + w1s[2] + w1s[3]) * 0.25;
    let c2 = (w2s[0] + w2s[1] + w2s[2] + w2s[3]) * 0.25;
    let iw = tri.inv_w;
    let mut inv_w = iw[0] + c1 * (iw[1] - iw[0]) + c2 * (iw[2] - iw[0]);
    if inv_w <= 0.0 {
        inv_w = f32::MIN_POSITIVE;
    }
    let inv_inv_w = 1.0 / inv_w;
    let pw1 = c1 * inv_inv_w;
    let pw2 = c2 * inv_inv_w;
    let mut vals = Vec::new();
    for v in src.chunks_exact(3) {
        let [a, d1, d2] = v else { continue };
        vals.push(a + pw1 * d1 + pw2 * d2);
    }
    let zt = tri.z;
    let zc = zt[0] + c1 * (zt[1] - zt[0]) + c2 * (zt[2] - zt[0]) + tri.depth_bias;
    (vals, zc)
}

pub(super) fn assert_f32_same(got: f32, want: f32, what: &str) {
    if want.is_nan() {
        assert!(got.is_nan(), "{what}: got {got}, want NaN");
    } else {
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "{what}: got {got}, want {want}"
        );
    }
}

pub(super) fn fill_vrs_sentinel(raster: &mut Raster<'_>, vary_stride: usize) {
    for v in 0..vary_stride {
        for slot in 0..QUADS_PER_BATCH {
            raster.batch.fs_in[v].0[slot] = Lane4::from_f32s(100.0, 101.0, 102.0, 103.0);
        }
    }
    for slot in 0..QUADS_PER_BATCH {
        raster.batch.depth[slot] = Lane4::from_f32s(-7.0, -8.0, -9.0, -10.0);
    }
}

pub(super) fn with_vrs_raster(vary: &[f32], vary_stride: usize, f: impl FnOnce(&mut Raster<'_>)) {
    let prog = red();
    let st = state(32, 32);
    let mut t = target(32, 32);
    let mut batch = Box::new(Batch::default());
    batch.reset(vary_stride);
    let mut vm = ShaderVm::new();
    let mut hiz = HizState::default();
    let mut consts = VrsConsts::default();
    let mut tile = Rect {
        x: 0,
        y: 0,
        w: 32,
        h: 32,
    };
    let samplers = NullSampler;
    let mut ctx = Box::new(DrawCtx {
        program: &prog,
        fs_uniforms: &[],
        samplers: &samplers,
        state: &st,
        clip: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        height: 32.0,
        vary_stride,
        flat_mask: 0,
        uses_discard: false,
        fast_color: None,
        fast_rgba: None,
        fast_packed: None,
        color_outputs: 1,
        writes_color: true,
        has_depth: false,
        has_stencil: false,
        cache: CachePlan::default(),
        builtin_mask: 0,
        needs_depth: false,
        has_pixel_test: false,
        opaque_direct_color: false,
        color_is_rgba8: true,
        force_opaque_alpha: false,
        line_batching: false,
        frag_depth: false,
        vrs_2x2: false,
    });
    let mut raster = Raster::new(
        &mut ctx,
        &[],
        vary,
        &mut batch,
        &mut t,
        None,
        &mut vm,
        None,
        &mut hiz,
        &mut consts,
        &mut tile,
    );
    raster.vrs = true;
    raster.vrs_coarse = false;
    f(&mut raster);
}

#[test]
pub(super) fn vrs_staged_quads_match_scalar_for_partial_and_full_slots() {
    let stride = 2usize;
    let src = [0.25f32, 0.5, -0.125, 0.75, -0.25, 0.375];
    let vary = src;
    let tri = vrs_test_tri([0.5, 1.5, 0.25], [-0.5, 0.5, 0.25]);
    let ws = |i: usize| {
        let x = i as f32 * 0.125;
        (
            Lane4::from_f32s(0.1 + x, 0.2 - x, 0.3 + x * 0.5, 0.4 - x * 0.25),
            Lane4::from_f32s(0.6 - x, 0.5 + x, 0.45 - x * 0.5, 0.35 + x * 0.25),
        )
    };
    for n in [1usize, 2, 3, 4, 5, 16] {
        with_vrs_raster(&vary, stride, |raster| {
            fill_vrs_sentinel(raster, stride);
            let mut exp_v = vec![[[100.0f32, 101.0, 102.0, 103.0]; QUADS_PER_BATCH]; stride];
            let mut exp_depth = [[-7.0f32, -8.0, -9.0, -10.0]; QUADS_PER_BATCH];
            for i in 0..n {
                let (w1, w2) = ws(i);
                let z = Lane4::from_f32s(-0.1 + i as f32 * 0.01, 0.2, 0.3, 0.4);
                raster.push_vrs_quad(&tri, i as i32 * 2, i as i32 * 2, 0xF, 0xF, w1, w2, z, &src);
                let (vals, zc) = vrs_scalar_center(&tri, w1, w2, &src);
                let slot = (i >> 2) & QUAD_MASK;
                let lane = i & 3;
                for (v, val) in vals.iter().enumerate() {
                    exp_v[v][slot][lane] = *val;
                }
                exp_depth[slot][lane] = zc;
            }
            raster.finish_staged_vrs(&tri);
            for (v, (fs, exp_v_slot)) in raster.batch.fs_in.iter().zip(exp_v.iter()).enumerate() {
                for (slot, exp_slot) in exp_v_slot.iter().enumerate() {
                    let got = fs.0[slot].to_f32s();
                    for lane in 0..4 {
                        assert_f32_same(
                            got[lane],
                            exp_slot[lane],
                            &format!("n={n} v={v} slot={slot} lane={lane}"),
                        );
                    }
                }
            }
            for (slot, (depth, exp_slot)) in
                raster.batch.depth.iter().zip(exp_depth.iter()).enumerate()
            {
                let got = depth.to_f32s();
                for lane in 0..4 {
                    assert_f32_same(
                        got[lane],
                        exp_slot[lane],
                        &format!("n={n} depth slot={slot} lane={lane}"),
                    );
                }
            }
            if n == 16 {
                assert_eq!(raster.batch.vrs_quads, 0, "a full batch flushes");
            } else {
                assert_eq!(raster.batch.vrs_quads, n);
            }
        });
    }
}

#[test]
pub(super) fn vrs_staged_quads_preserve_lanes_across_two_triangles_in_one_slot() {
    let stride = 1usize;
    let src1 = [0.2f32, 0.4, -0.3];
    let src2 = [0.9f32, -0.6, 0.25];
    let mut vary = Vec::new();
    vary.extend_from_slice(&src1);
    vary.extend_from_slice(&src2);
    let mut tri1 = vrs_test_tri([0.5, 1.25, 0.75], [-0.4, 0.2, 0.6]);
    tri1.vary_base = 0;
    let mut tri2 = vrs_test_tri([1.5, 0.25, 2.0], [0.3, -0.5, 0.1]);
    tri2.vary_base = src1.len();
    with_vrs_raster(&vary, stride, |raster| {
        fill_vrs_sentinel(raster, stride);
        let mut exp_v = [[[100.0f32, 101.0, 102.0, 103.0]; QUADS_PER_BATCH]; 1];
        let mut exp_depth = [[-7.0f32, -8.0, -9.0, -10.0]; QUADS_PER_BATCH];
        let mut push = |raster: &mut Raster<'_>, tri: &PreparedTri, count: usize, start: usize| {
            let src = &vary[tri.vary_base..tri.vary_base + 3 * stride];
            for i in 0..count {
                let q = start + i;
                let k = q as f32;
                let w1 = Lane4::from_f32s(
                    0.15 + k * 0.03,
                    0.25 - k * 0.02,
                    0.35 + k * 0.01,
                    0.45 - k * 0.04,
                );
                let w2 = Lane4::from_f32s(
                    0.55 - k * 0.02,
                    0.65 + k * 0.03,
                    0.75 - k * 0.01,
                    0.85 + k * 0.02,
                );
                let z = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
                raster.push_vrs_quad(tri, q as i32 * 2, 0, 0xF, 0xF, w1, w2, z, src);
                let (vals, zc) = vrs_scalar_center(tri, w1, w2, src);
                let slot = (q >> 2) & QUAD_MASK;
                let lane = q & 3;
                exp_v[0][slot][lane] = vals[0];
                exp_depth[slot][lane] = zc;
            }
            raster.finish_staged_vrs(tri);
        };
        push(raster, &tri1, 2, 0);
        push(raster, &tri2, 3, 2);
        assert_eq!(raster.batch.vrs_quads, 5);
        assert_eq!(raster.batch.cov & 0x1F, 0x1F);
        for slot in 0..QUADS_PER_BATCH {
            let got = raster.batch.fs_in[0].0[slot].to_f32s();
            for lane in 0..4 {
                assert_f32_same(
                    got[lane],
                    exp_v[0][slot][lane],
                    &format!("slot={slot} lane={lane}"),
                );
            }
            let got_z = raster.batch.depth[slot].to_f32s();
            for lane in 0..4 {
                assert_f32_same(
                    got_z[lane],
                    exp_depth[slot][lane],
                    &format!("depth slot={slot} lane={lane}"),
                );
            }
        }
    });
}

#[test]
pub(super) fn vrs_staged_quad_matches_scalar_for_non_positive_and_nan_inv_w() {
    let stride = 1usize;
    let src = [0.4f32, 0.7, -0.5];
    let vary = src;
    let cases = [
        (
            "non_positive",
            vrs_test_tri([0.0, -1.0, -2.0], [-0.2, 0.3, 0.4]),
        ),
        (
            "crosses_zero",
            vrs_test_tri([0.5, -1.0, 0.75], [0.1, -0.4, 0.2]),
        ),
        ("nan", vrs_test_tri([f32::NAN, 0.5, 1.0], [0.0, 0.5, -0.5])),
    ];
    for (name, tri) in cases {
        with_vrs_raster(&vary, stride, |raster| {
            fill_vrs_sentinel(raster, stride);
            let w1 = Lane4::splat_f32(1.0);
            let w2 = Lane4::splat_f32(1.0);
            let z = Lane4::from_f32s(-0.3, 0.1, 0.5, 0.2);
            for i in 0..3 {
                raster.push_vrs_quad(&tri, i * 2, 0, 0xF, 0xF, w1, w2, z, &src);
            }
            raster.finish_staged_vrs(&tri);
            let (vals, zc) = vrs_scalar_center(&tri, w1, w2, &src);
            let got = raster.batch.fs_in[0].0[0].to_f32s();
            for (lane, g) in got.iter().enumerate().take(3) {
                assert_f32_same(*g, vals[0], &format!("{name} lane {lane}"));
            }
            let got_z = raster.batch.depth[0].to_f32s();
            for (lane, g) in got_z.iter().enumerate().take(3) {
                assert_f32_same(*g, zc, &format!("{name} z lane {lane}"));
            }
            assert_f32_same(got[3], 103.0, &format!("{name} untouched lane"));
        });
    }
}

#[test]
pub(super) fn write_pixel_color_rgba32f_and_blended_rgba8_match_slow() {
    let (w, h) = (8u32, 4u32);
    let n = (w * h) as usize;
    let colors = [
        [0.25, 0.5, 0.75, 0.125],
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        [2.5, -3.0, 1e30, 0.0],
        [1.0, 0.0, 0.5, 1.0],
    ];
    for force in [false, true] {
        for att in [0usize, 1] {
            let mut st = state(w, h);
            st.force_opaque_alpha = force;
            st.draw_buffers = [None, None, None, None];
            st.draw_buffers[att] = Some(att);
            let make = || {
                let mut t = target(w, h);
                t.colors[att] = Some(ColorPlane::new_rgba32f(w, h));
                t
            };
            let mut fast = make();
            let mut slow = make();
            for idx in 0..n {
                let c = colors[idx % colors.len()];
                write_pixel_color(&st, &mut fast, idx, att, c[0], c[1], c[2], c[3]);
                write_pixel_color_slow(
                    &st,
                    &mut slow,
                    idx,
                    att,
                    c[0].to_bits(),
                    c[1].to_bits(),
                    c[2].to_bits(),
                    c[3].to_bits(),
                );
            }
            match (
                fast.colors[att].as_ref().unwrap(),
                slow.colors[att].as_ref().unwrap(),
            ) {
                (ColorPlane::Rgba32F(a), ColorPlane::Rgba32F(b)) => {
                    for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                        assert_eq!(x.to_bits(), y.to_bits(), "force={force} att={att} lane {i}");
                    }
                }
                _ => panic!("expected Rgba32F planes"),
            }
        }
    }
    let mut seed = 0x1234_5678u32;
    let mut initial = Vec::with_capacity(n * 4);
    for _ in 0..n * 4 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        initial.push((seed >> 24) as u8);
    }
    let blends = [
        ("src_alpha", src_alpha_blend(false)),
        ("alpha_one", src_alpha_blend(true)),
        ("keep_alpha", src_alpha_keep_alpha_blend()),
        ("premult", premult_blend()),
        ("one_one", one_one_blend()),
        (
            "src_alpha_one",
            src_alpha_one_blend(SrcAlphaOneAlpha::SrcAlpha),
        ),
        (
            "src_alpha_one_alpha_one",
            src_alpha_one_blend(SrcAlphaOneAlpha::One),
        ),
        (
            "src_alpha_one_keep",
            src_alpha_one_blend(SrcAlphaOneAlpha::Keep),
        ),
        (
            "reverse_subtract",
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcAlpha,
                dst_rgb: BlendFactor::OneMinusSrcAlpha,
                src_alpha: BlendFactor::SrcAlpha,
                dst_alpha: BlendFactor::OneMinusSrcAlpha,
                eq_rgb: BlendEquation::ReverseSubtract,
                eq_alpha: BlendEquation::ReverseSubtract,
                ..BlendState::default()
            },
        ),
    ];
    for (name, blend) in blends {
        for force in [false, true] {
            let mut st = state(w, h);
            st.blend = blend;
            st.force_opaque_alpha = force;
            let make = || {
                let mut t = target(w, h);
                let mut plane = ColorPlane::new_rgba8(w, h);
                if let ColorPlane::Rgba8(px) = &mut plane {
                    px.bytes.copy_from_slice(&initial);
                }
                t.colors[0] = Some(plane);
                t
            };
            let mut fast = make();
            let mut slow = make();
            for idx in 0..n {
                let c = colors[idx % colors.len()];
                write_pixel_color(&st, &mut fast, idx, 0, c[0], c[1], c[2], c[3]);
                write_pixel_color_slow(
                    &st,
                    &mut slow,
                    idx,
                    0,
                    c[0].to_bits(),
                    c[1].to_bits(),
                    c[2].to_bits(),
                    c[3].to_bits(),
                );
            }
            let bytes = |t: &RenderTarget| match t.colors[0].as_ref().unwrap() {
                ColorPlane::Rgba8(px) => px.bytes.clone(),
                _ => panic!("expected Rgba8"),
            };
            assert_eq!(bytes(&fast), bytes(&slow), "blend {name} force={force}");
        }
    }
}

/// Sampler wrapper that hides `fast_2d_unit`, forcing the scalar `sample_2d` fallback.
pub(super) struct ScalarSampler<'a>(&'a BoundSamplers<'a>);

impl TextureSampler for ScalarSampler<'_> {
    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.0.sample_2d(sampler, u, v)
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.0.sample_2d_lod(sampler, u, v, lod)
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.0.sample_cube(sampler, x, y, z)
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.0.texel_fetch_2d(sampler, x, y, lod)
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        self.0.texture_size_2d(sampler, lod)
    }
}

/// POT RGBA8 texture with non-linear channels and an optional alpha ramp.
pub(super) fn sampled_pot_texture(w: u32, h: u32, alpha_ramp: bool) -> Texture {
    let mut bytes = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            bytes.extend_from_slice(&[
                ((x * 17 + y * 29) % 256) as u8,
                ((x * x * 7 + y * 13) % 256) as u8,
                ((x * 3 + y * y * 5) % 256) as u8,
                if alpha_ramp {
                    ((x * 7 + y * 5) % 256) as u8
                } else {
                    255
                },
            ]);
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        w,
        h,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("texture upload");
    tex
}

pub(super) const VS_SAMPLED_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const FS_SAMPLED_UV: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;

pub(super) fn render_sampled_opaque(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    samplers: &dyn TextureSampler,
    w: u32,
    h: u32,
) -> RenderTarget {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        verts,
        prog,
        &[],
        samplers,
        st,
        &mut t,
        &mut vm,
    );
    t
}

/// Interior, edge, perspective, and forced-alpha sampled opaque draws must match the
/// scalar `sample_2d` path bit for bit under every fast wrap mode.
#[test]
pub(super) fn sampled_opaque_fast_unit_batches_match_scalar_sample_2d() {
    let prog = program(VS_SAMPLED_UV, FS_SAMPLED_UV);
    assert!(matches!(
        prog.fs.reflection.trivial,
        Some(TrivialFragment::Sampled2D { .. })
    ));
    let tex = sampled_pot_texture(32, 32, true);
    let wraps = [
        WrapMode::ClampToEdge,
        WrapMode::Repeat,
        WrapMode::MirroredRepeat,
    ];
    for &wrap in &wraps {
        for force_alpha in [false, true] {
            let mut bound = BoundSamplers::new();
            let sampler = SamplerState {
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            assert!(bound.bind(0, &tex, sampler));
            assert!(
                bound.fast_2d_unit(0).is_some(),
                "POT linear unit must resolve"
            );
            let scalar = ScalarSampler(&bound);
            assert!(
                scalar.fast_2d_unit(0).is_none(),
                "scalar wrapper must hide the unit"
            );

            // Huge triangle covering the whole target, so every tile is interior.
            let cover = |x: f32, y: f32, z: f32, w: f32| {
                varying(x, y, z, w, &[x * 0.5 + 0.5, (1.0 - y) * 0.5])
            };
            let affine_verts = [
                cover(-3.0, 3.0, 0.0, 1.0),
                cover(7.0, 3.0, 0.0, 1.0),
                cover(-3.0, -7.0, 0.0, 1.0),
            ];
            let mut st = state(64, 64);
            st.force_opaque_alpha = force_alpha;
            let fast = render_sampled_opaque(&prog, &st, &affine_verts, &bound, 64, 64);
            let slow = render_sampled_opaque(&prog, &st, &affine_verts, &scalar, 64, 64);
            assert_identical(&fast, &slow);
            assert!(fast.primary_rgba8().unwrap().iter().any(|b| *b != 0));

            // Same coverage with varying clip `w`, forcing perspective interpolation.
            let persp_verts = [
                cover(-3.0, 3.0, 0.0, 1.0),
                cover(14.0, 6.0, 0.0, 2.0),
                cover(-12.0, -28.0, 0.0, 4.0),
            ];
            let fast = render_sampled_opaque(&prog, &st, &persp_verts, &bound, 64, 64);
            let slow = render_sampled_opaque(&prog, &st, &persp_verts, &scalar, 64, 64);
            assert_identical(&fast, &slow);

            // Odd scissor origin plus a diagonal quad exercises partial edge quads.
            let mut st = state(70, 50);
            st.force_opaque_alpha = force_alpha;
            st.scissor = Some(Rect {
                x: 1,
                y: 1,
                w: 69,
                h: 49,
            });
            let quad = [
                varying(-1.0, -1.0, 0.0, 1.0, &[0.0, 1.0]),
                varying(1.0, -1.0, 0.0, 1.0, &[1.0, 1.0]),
                varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0]),
                varying(-1.0, -1.0, 0.0, 1.0, &[0.0, 1.0]),
                varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0]),
                varying(-1.0, 1.0, 0.0, 1.0, &[0.0, 0.0]),
            ];
            let fast = render_sampled_opaque(&prog, &st, &quad, &bound, 70, 50);
            let slow = render_sampled_opaque(&prog, &st, &quad, &scalar, 70, 50);
            assert_identical(&fast, &slow);

            // Negative control: forced alpha must change the texture alpha bytes.
            if !force_alpha && wrap == WrapMode::ClampToEdge {
                let mut forced = st;
                forced.force_opaque_alpha = true;
                let a = render_sampled_opaque(&prog, &st, &quad, &bound, 70, 50);
                let b = render_sampled_opaque(&prog, &forced, &quad, &bound, 70, 50);
                let pa = a.primary_rgba8().unwrap();
                let pb = b.primary_rgba8().unwrap();
                assert!(
                    pa.chunks_exact(4)
                        .zip(pb.chunks_exact(4))
                        .any(|(x, y)| x[3] != y[3]),
                    "force_opaque_alpha must affect sampled alpha"
                );
            }
        }
    }
}

/// Packed strip and batch writes must match `sample_into` plus `pack_rgba8_quad` bit
/// for bit across POT sizes, wraps, odd tile rects, partial coverage, and forced alpha.
#[test]
pub(super) fn sampled_opaque_packed_strip_and_batch_match_sample_into_pack() {
    let sizes = [
        (1u32, 1u32),
        (2, 2),
        (4, 4),
        (8, 4),
        (4, 8),
        (16, 16),
        (32, 32),
    ];
    let wraps = [
        (WrapMode::Repeat, WrapMode::Repeat),
        (WrapMode::ClampToEdge, WrapMode::Repeat),
        (WrapMode::Repeat, WrapMode::ClampToEdge),
        (WrapMode::MirroredRepeat, WrapMode::Repeat),
        (WrapMode::Repeat, WrapMode::MirroredRepeat),
    ];
    let coords = [0.0f32, 0.0625, 0.25, 0.5, 0.75, 0.999, 1.0, 1.25, 2.5, -0.5];
    let mut u_buf = [Lane4::zero(); 4];
    let mut v_buf = [Lane4::zero(); 4];
    for q in 0..4 {
        u_buf[q] = Lane4::from_f32s(
            coords[(q * 3) % coords.len()],
            coords[(q * 3 + 1) % coords.len()],
            coords[(q * 3 + 2) % coords.len()],
            coords[(q * 3 + 4) % coords.len()],
        );
        v_buf[q] = Lane4::from_f32s(
            coords[(q * 2 + 5) % coords.len()],
            coords[(q * 2 + 6) % coords.len()],
            coords[(q * 2 + 7) % coords.len()],
            coords[(q * 2 + 8) % coords.len()],
        );
    }
    let tiles = [
        Rect {
            x: 1,
            y: 3,
            w: 32,
            h: 32,
        },
        Rect {
            x: 2,
            y: 2,
            w: 32,
            h: 32,
        },
    ];
    let strip_pos = [(2, 4), (26, 32)];
    let mut checked = 0usize;
    for &(w, h) in &sizes {
        let tex = sampled_pot_texture(w, h, true);
        for &(wrap_s, wrap_t) in &wraps {
            let mut bound = BoundSamplers::new();
            let sampler = SamplerState {
                wrap_s,
                wrap_t,
                ..SamplerState::default()
            };
            assert!(bound.bind(0, &tex, sampler));
            let unit = bound.fast_2d_unit(0).expect("POT linear unit");
            let mirrored = matches!(wrap_s, WrapMode::MirroredRepeat)
                || matches!(wrap_t, WrapMode::MirroredRepeat);
            let u16 = Lane16(u_buf);
            let v16 = Lane16(v_buf);
            for alpha_byte in [0u8, 0xFF] {
                for (ti, &tile) in tiles.iter().enumerate() {
                    let (qx, qy) = strip_pos[ti];
                    let mut probe = [[0u8; 4]; 16];
                    let packed =
                        unit.sample_u8_packed_4quads(&u16, &v16, 0xF, alpha_byte, &mut probe);
                    assert_eq!(packed, !mirrored, "{w}x{h} {wrap_s:?}/{wrap_t:?}");
                    let mut got = TileCache::default();
                    write_sampled_quad_strip(
                        &mut got, tile, unit, &u_buf, &v_buf, qx, qy, alpha_byte,
                    );
                    let mut want = TileCache::default();
                    let active = Lane16([Lane4::all_ones(); 4]);
                    let mut rgba = [Lane16::zero(); 4];
                    unit.sample_into(&u16, &v16, &active, &mut rgba);
                    let ly = (qy - tile.y) as usize;
                    let lx = (qx - tile.x) as usize;
                    for q in 0..4 {
                        let [p0, p1, p2, p3] =
                            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
                        let at = ly * TILE_STRIDE + lx + 2 * q;
                        want.color[at] = [p0[0], p0[1], p0[2], p0[3] | alpha_byte];
                        want.color[at + 1] = [p1[0], p1[1], p1[2], p1[3] | alpha_byte];
                        let bot = at + TILE_STRIDE;
                        want.color[bot] = [p2[0], p2[1], p2[2], p2[3] | alpha_byte];
                        want.color[bot + 1] = [p3[0], p3[1], p3[2], p3[3] | alpha_byte];
                    }
                    assert_eq!(
                        got.color, want.color,
                        "strip {w}x{h} {wrap_s:?}/{wrap_t:?} alpha {alpha_byte}"
                    );
                    checked += 1;

                    let covs = [0xFu32, 0b0101, 0b1010, 0b1110];
                    let mut qx_buf = [0i32; 4];
                    let mut qy_buf = [0i32; 4];
                    let mut cov_buf = [0u32; 4];
                    for q in 0..4 {
                        qx_buf[q] = tile.x + 1 + 2 * q as i32;
                        qy_buf[q] = tile.y + 1 + 2 * (q & 1) as i32;
                        cov_buf[q] = covs[q];
                    }
                    for n in 1..=4usize {
                        let mut got = TileCache::default();
                        let rows = write_sampled_quad_batch(
                            &mut got, tile, unit, &u_buf, &v_buf, &qx_buf, &qy_buf, &cov_buf, n,
                            alpha_byte,
                        );
                        let mut want = TileCache::default();
                        let mut want_rows = 0u32;
                        let active = if n == 4 {
                            Lane16([Lane4::all_ones(); 4])
                        } else {
                            Lane16(core::array::from_fn(|q| {
                                if q < n {
                                    Lane4::all_ones()
                                } else {
                                    Lane4::zero()
                                }
                            }))
                        };
                        let mut rgba = [Lane16::zero(); 4];
                        unit.sample_into(&u16, &v16, &active, &mut rgba);
                        for q in 0..n {
                            let [p0, p1, p2, p3] = pack_rgba8_quad(
                                rgba[0].0[q],
                                rgba[1].0[q],
                                rgba[2].0[q],
                                rgba[3].0[q],
                            );
                            let px = [
                                [p0[0], p0[1], p0[2], p0[3] | alpha_byte],
                                [p1[0], p1[1], p1[2], p1[3] | alpha_byte],
                                [p2[0], p2[1], p2[2], p2[3] | alpha_byte],
                                [p3[0], p3[1], p3[2], p3[3] | alpha_byte],
                            ];
                            let qx = qx_buf[q];
                            let qy = qy_buf[q];
                            let cov = cov_buf[q];
                            if cov == 0xF {
                                let lane0 = ((qy - tile.y) as usize * TILE_STRIDE
                                    + (qx - tile.x) as usize)
                                    & TILE_MASK;
                                want.color[lane0] = px[0];
                                want.color[(lane0 + 1) & TILE_MASK] = px[1];
                                want.color[(lane0 + TILE_STRIDE) & TILE_MASK] = px[2];
                                want.color[(lane0 + TILE_STRIDE + 1) & TILE_MASK] = px[3];
                            } else {
                                let mut m = cov;
                                while m != 0 {
                                    let i = m.trailing_zeros() as usize;
                                    m &= m - 1;
                                    let p = qx + (i as i32 & 1);
                                    let y = qy + (i as i32 >> 1);
                                    let idx = ((y - tile.y) as usize * TILE_STRIDE
                                        + (p - tile.x) as usize)
                                        & TILE_MASK;
                                    want.color[idx] = px[i & 3];
                                }
                            }
                            want_rows |= quad_row_mask(qy, tile.y, cov);
                        }
                        assert_eq!(
                            got.color, want.color,
                            "batch {w}x{h} {wrap_s:?}/{wrap_t:?} n {n}"
                        );
                        assert_eq!(
                            rows, want_rows,
                            "batch rows {w}x{h} {wrap_s:?}/{wrap_t:?} n {n}"
                        );
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked > 0);

    let tex = sampled_pot_texture(8, 8, true);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &tex, SamplerState::default()));
    let unit = bound.fast_2d_unit(0).expect("POT linear unit");
    let huge_u = [Lane4::splat_f32(1e30); 4];
    let huge_v = [Lane4::splat_f32(0.5); 4];
    let tile = Rect {
        x: 0,
        y: 0,
        w: 32,
        h: 32,
    };
    let mut probe = [[0u8; 4]; 16];
    assert!(!unit.sample_u8_packed_4quads(&Lane16(huge_u), &Lane16(huge_v), 0xF, 0, &mut probe,));
    let mut got = TileCache::default();
    write_sampled_quad_strip(&mut got, tile, unit, &huge_u, &huge_v, 0, 0, 0xFF);
    let mut want = TileCache::default();
    let mut rgba = [Lane16::zero(); 4];
    let active = Lane16([Lane4::all_ones(); 4]);
    unit.sample_into(&Lane16(huge_u), &Lane16(huge_v), &active, &mut rgba);
    for q in 0..4 {
        let [p0, p1, p2, p3] =
            pack_rgba8_quad(rgba[0].0[q], rgba[1].0[q], rgba[2].0[q], rgba[3].0[q]);
        let at = 2 * q;
        want.color[at] = [p0[0], p0[1], p0[2], p0[3] | 0xFF];
        want.color[at + 1] = [p1[0], p1[1], p1[2], p1[3] | 0xFF];
        want.color[at + TILE_STRIDE] = [p2[0], p2[1], p2[2], p2[3] | 0xFF];
        want.color[at + TILE_STRIDE + 1] = [p3[0], p3[1], p3[2], p3[3] | 0xFF];
    }
    assert_eq!(got.color, want.color, "huge UV fallback");
}

/// Sampled opaque renders over POT widths and odd scissor tiles must match the scalar
/// `sample_2d` path bit for bit under Repeat, ClampToEdge, mirrored fallback, and alpha.
#[test]
pub(super) fn sampled_opaque_packed_render_matches_scalar_across_pot_sizes() {
    let prog = program(VS_SAMPLED_UV, FS_SAMPLED_UV);
    let sizes = [(1u32, 1u32), (2, 4), (4, 2), (8, 8), (16, 4)];
    let wraps = [
        WrapMode::ClampToEdge,
        WrapMode::Repeat,
        WrapMode::MirroredRepeat,
    ];
    let quad = [
        varying(-1.0, -1.0, 0.0, 1.0, &[-0.25, 1.25]),
        varying(1.0, -1.0, 0.0, 1.0, &[1.25, 1.25]),
        varying(1.0, 1.0, 0.0, 1.0, &[1.25, -0.25]),
        varying(-1.0, -1.0, 0.0, 1.0, &[-0.25, 1.25]),
        varying(1.0, 1.0, 0.0, 1.0, &[1.25, -0.25]),
        varying(-1.0, 1.0, 0.0, 1.0, &[-0.25, -0.25]),
    ];
    for &(w, h) in &sizes {
        let tex = sampled_pot_texture(w, h, true);
        for &wrap in &wraps {
            let mut bound = BoundSamplers::new();
            let sampler = SamplerState {
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            assert!(bound.bind(0, &tex, sampler));
            let scalar = ScalarSampler(&bound);
            for force_alpha in [false, true] {
                let mut st = state(37, 29);
                st.force_opaque_alpha = force_alpha;
                st.scissor = Some(Rect {
                    x: 1,
                    y: 1,
                    w: 35,
                    h: 27,
                });
                let fast = render_sampled_opaque(&prog, &st, &quad, &bound, 37, 29);
                let slow = render_sampled_opaque(&prog, &st, &quad, &scalar, 37, 29);
                assert_identical(&fast, &slow);
            }
        }
    }
}
