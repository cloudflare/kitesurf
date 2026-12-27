// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Compiles a shader with `n` scalar linear varyings, optionally with an explicit
/// derivative so a VRS draw selects the coarse super-quad packing.
pub(super) fn affine_varying_program(n: usize, derivatives: bool) -> CompiledProgram {
    let mut vs = String::from("precision highp float;\nattribute vec2 a_pos;\n");
    let mut fs =
        String::from("#extension GL_OES_standard_derivatives : enable\nprecision highp float;\n");
    for i in 0..n {
        vs.push_str(&format!("varying float v{i};\n"));
        fs.push_str(&format!("varying float v{i};\n"));
    }
    vs.push_str("void main() {\n");
    for i in 0..n {
        let ax = (i as f32 - n as f32 * 0.5) * 0.02;
        let ay = (i as f32 * 0.7 - 0.3) * 0.02;
        vs.push_str(&format!(
            "  v{i} = a_pos.x * {ax:?} + a_pos.y * {ay:?} + 0.5;\n"
        ));
    }
    vs.push_str("  gl_Position = vec4(a_pos, 0.0, 1.0);\n}\n");
    fs.push_str("void main() {\n  float s = ");
    let weight = 1.0 / n as f32;
    for i in 0..n {
        if i != 0 {
            fs.push_str(" + ");
        }
        fs.push_str(&format!("v{i} * {weight:?}"));
    }
    fs.push_str(";\n");
    if derivatives {
        fs.push_str("  s += dFdx(v0) * 0.01;\n");
    }
    fs.push_str("  gl_FragColor = vec4(s, s * 0.7 + 0.15, s * 0.4 + 0.3, 1.0);\n}\n");
    program(&vs, &fs)
}

pub(super) fn affine_triangle(n: usize) -> Vec<ClipVertex> {
    let big = [
        [-3.0f32, -2.0, 0.0, 1.0],
        [5.0, -3.0, 0.0, 1.0],
        [-1.0, 6.0, 0.0, 1.0],
    ];
    big.iter()
        .map(|&[x, y, z, w]| {
            let slots: Vec<f32> = (0..n)
                .map(|i| {
                    let ax = (i as f32 - n as f32 * 0.5) * 0.02;
                    let ay = (i as f32 * 0.7 - 0.3) * 0.02;
                    0.5 + x * ax + y * ay
                })
                .collect();
            varying(x, y, z, w, &slots)
        })
        .collect()
}

/// The direct affine strip path (fine and coarse VRS) must match the generic tile
/// interpolation within one byte across varying counts 1..8, odd tile grids, and
/// overlapping triangles that leave a previous triangle's batch pending.
#[test]
pub(super) fn direct_affine_strip_matches_generic_across_varyings_and_vrs() {
    let sizes = [(37u32, 29u32), (53, 31)];
    for n in 1..=8usize {
        let prog = affine_varying_program(n, false);
        assert_eq!(prog.total_varying_slots as usize, n);
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "shader must use the VM path"
        );
        let verts = affine_triangle(n);
        for &(w, h) in &sizes {
            let mut st = state(w, h);
            st.viewport = Rect {
                x: 1,
                y: 1,
                w: w as i32 - 2,
                h: h as i32 - 2,
            };
            let mut fast = target(w, h);
            let mut raster = Rasterizer::new();
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut fast,
                &mut vm,
            );
            assert!(
                raster.direct_affine_quads > 0,
                "fine direct affine path not exercised for {n} varyings on {w}x{h}"
            );
            let generic = render_untested(&prog, &generic_state(st), &verts, w, h);
            assert_pixels_close(&fast, &generic, 1);
            assert!(fast.primary_rgba8().unwrap().iter().any(|&b| b != 0));
        }

        // A small partial triangle in the first tile leaves pending quads before the
        // huge covered triangle starts; the direct path must flush them first.
        let (w, h) = (37u32, 29u32);
        let mut multi = Vec::new();
        for (x, y) in [
            (clip_x(2, w), clip_y(2, h)),
            (clip_x(7, w), clip_y(2, h)),
            (clip_x(2, w), clip_y(5, h)),
        ] {
            let slots: Vec<f32> = (0..n)
                .map(|i| {
                    let ax = (i as f32 - n as f32 * 0.5) * 0.02;
                    let ay = (i as f32 * 0.7 - 0.3) * 0.02;
                    0.9 + x * ax + y * ay
                })
                .collect();
            multi.push(varying(x, y, 0.0, 1.0, &slots));
        }
        multi.extend_from_slice(&verts);
        let mut st = state(w, h);
        st.viewport = Rect {
            x: 1,
            y: 1,
            w: w as i32 - 2,
            h: h as i32 - 2,
        };
        let mut fast = target(w, h);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &multi,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert!(
            raster.direct_affine_quads > 0,
            "multi-triangle direct affine path not exercised for {n} varyings"
        );
        let generic = render_untested(&prog, &generic_state(st), &multi, w, h);
        assert_pixels_close(&fast, &generic, 1);

        // Coarse VRS direct affine path against the generic super-quad path. A mipmapped
        // sampler selects the coarse packing now that explicit derivatives disable VRS.
        let vprog = affine_varying_program(n, false);
        let tex = rgba_texture(64, 64, true);
        let mut vrs_samplers = BoundSamplers::new();
        let sampler = SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..SamplerState::default()
        };
        assert!(vrs_samplers.bind(0, &tex, sampler));
        assert!(vrs_samplers.any_mip_or_dual_filter());
        let vverts = affine_triangle(n);
        for &(w, h) in &sizes {
            let st = state(w, h);
            let mut fast = target(w, h);
            let mut raster = Rasterizer::new();
            raster.set_vrs_2x2(true);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &vverts,
                &vprog,
                &[],
                &vrs_samplers,
                &st,
                &mut fast,
                &mut vm,
            );
            assert!(
                raster.direct_affine_quads > 0,
                "VRS direct affine path not exercised for {n} varyings on {w}x{h}"
            );
            assert!(raster.vrs_quads_pushed > 0, "VRS must queue quad centres");
            let mut reference = target(w, h);
            let mut ref_raster = Rasterizer::new();
            ref_raster.set_vrs_2x2(true);
            ref_raster.force_vrs_generic = true;
            let mut ref_vm = ShaderVm::new();
            ref_raster.draw_primitives(
                PrimitiveMode::Triangles,
                &vverts,
                &vprog,
                &[],
                &vrs_samplers,
                &st,
                &mut reference,
                &mut ref_vm,
            );
            assert_eq!(ref_raster.direct_affine_quads, 0);
            assert_pixels_close(&fast, &reference, 1);
        }
    }
}

/// Top-left pixel boundary to clip-space `x` for a `w`-wide target.
pub(super) fn clip_x(px: i32, w: u32) -> f32 {
    px as f32 / w as f32 * 2.0 - 1.0
}

/// Top-left pixel boundary to clip-space `y` for an `h`-tall target.
pub(super) fn clip_y(py: i32, h: u32) -> f32 {
    1.0 - py as f32 / h as f32 * 2.0
}

/// The early-Z tile path hoists the per-triangle `z`/`inv_w` splats once per tile and
/// keeps quad origins instead of per-lane arrays; the generic tile loop must match it
/// byte for byte across tile seams, scanline rows, and a rejected far triangle.
#[test]
pub(super) fn opaque_zless_matches_generic_across_tiles_and_rows() {
    let prog = untested_program();
    let black = program(VS_BASIC, &fs_const([0.0, 0.0, 0.0, 1.0]));
    let r = &prog.fs.reflection;
    let mut st = state(96, 64);
    st.depth = depth_state();
    // `fast_opaque` requires exactly this draw shape: one opaque output, no stencil,
    // no blend, no discard, and a LESS depth test that also writes.
    assert!(r.trivial.is_none() && !r.uses_discard && r.color_output_count == 1);
    assert!(!st.stencil.enabled && !st.blend.enabled && st.color_mask == [true; 4]);
    assert_eq!(st.draw_buffers[0], Some(0));
    // A non-zero polygon offset makes `interp_depth` take its biased branch.
    st.polygon_offset_enabled = true;
    st.polygon_offset_units = 1.0;

    // One multi-tile triangle with perspective-varying `w`, so `inv_w` and `z` both
    // vary per pixel, then a single-tile near triangle and a far triangle that
    // overlaps the base in the bottom-left quadrant and must lose every early-Z test.
    let big = [
        varying(-1.0, -1.0, -0.6, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(3.0, -1.0, 0.2, 2.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(-1.0, 3.0, -0.2, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let near = [
        varying(-0.2, -0.1, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
        varying(0.2, -0.1, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
        varying(0.2, -0.5, -0.9, 1.0, &[1.0, 1.0, 0.0, 1.0]),
    ];
    let far = [
        varying(
            clip_x(30, 96),
            clip_y(0, 64),
            0.9,
            1.0,
            &[1.0, 0.0, 1.0, 1.0],
        ),
        varying(
            clip_x(95, 96),
            clip_y(10, 64),
            0.9,
            1.0,
            &[1.0, 0.0, 1.0, 1.0],
        ),
        varying(
            clip_x(30, 96),
            clip_y(60, 64),
            0.9,
            1.0,
            &[1.0, 0.0, 1.0, 1.0],
        ),
    ];
    let render = |st: &DrawState| {
        let mut t = target(96, 64);
        // A depth-free black background leaves depth at 1.0 and fills every pixel.
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(0.0),
            &black,
            &state(96, 64),
            &mut t,
        );
        for verts in [&big[..], &near[..], &far[..]] {
            draw(PrimitiveMode::Triangles, verts, &prog, st, &mut t);
        }
        t
    };
    let fast = render(&st);
    let generic = render(&generic_state(st));
    assert_identical(&fast, &generic);
    for y in 0..64usize {
        for x in 0..96usize {
            let p = pixel(&fast, x, y);
            assert_eq!(p[3], 255, "hole at ({x}, {y})");
            if (32..44).contains(&x) && (30..44).contains(&y) {
                assert!(p[0] < 200 || p[2] < 200, "far leaked at ({x}, {y})");
            }
        }
    }
    assert_eq!(pixel(&fast, 48, 40), [255, 255, 0, 255]);
    let depth = fast.depth.as_ref().expect("depth attachment");
    assert!((depth[40 * 96 + 48] - 0.05).abs() < 1e-5, "near depth");
    // The base triangle's depth ramps across its face, so a wrong `tri_lane` delta
    // or a stale batch depth shows up here; 0.3682813 is its barycentric value at (40, 26).
    assert!(
        (depth[26 * 96 + 40] - 0.368_281_3).abs() < 1e-5,
        "base depth"
    );
    // Outside the base triangle the far triangle is nearest, so it must shade there.
    assert_eq!(pixel(&fast, 88, 13), [255, 0, 255, 255]);
    assert!((depth[13 * 96 + 88] - 0.95).abs() < 1e-5, "far depth");
}

/// The trivial-accept loop skips every per-quad edge compare once the clipped box's
/// four corner samples pass each fill rule. A large depth-tested triangle must stay
/// byte-identical to the general path, and a triangle crossing a tile seam must not
/// qualify for the shortcut.
#[test]
pub(super) fn opaque_zless_trivial_accept_matches_generic() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let r = &prog.fs.reflection;
    assert!(r.trivial.is_none() && !r.uses_discard && r.color_output_count == 1);
    assert!(!st.stencil.enabled && !st.blend.enabled && st.color_mask == [true; 4]);
    assert_eq!(st.draw_buffers[0], Some(0));

    // All three edges sit outside the viewport, so every tile box is strictly inside.
    let covering = [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(3.0, -1.0, 0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(-1.0, 3.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(64, 64);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &covering,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut fast,
        &mut vm,
    );
    assert_eq!(raster.tris.len(), 1);
    for ty in 0..2 {
        for tx in 0..2 {
            let (x, y) = (tx * 32, ty * 32);
            assert!(
                box_interior(&raster.tris[0], x, y, x + 32, y + 32),
                "tile ({tx}, {ty}) must take the trivial-accept branch"
            );
        }
    }
    let generic = render_untested(&prog, &generic_state(st), &covering, 64, 64);
    assert_identical(&fast, &generic);
    assert_eq!(pixel(&fast, 32, 32)[3], 255);
    assert_ne!(pixel(&fast, 8, 8), pixel(&fast, 56, 8));

    // A thin triangle crossing the x = 32 seam: neither touched tile is fully covered.
    let crossing = [
        varying(
            clip_x(20, 64),
            clip_y(16, 64),
            0.0,
            1.0,
            &[1.0, 1.0, 0.0, 1.0],
        ),
        varying(
            clip_x(44, 64),
            clip_y(16, 64),
            0.0,
            1.0,
            &[1.0, 1.0, 0.0, 1.0],
        ),
        varying(
            clip_x(32, 64),
            clip_y(20, 64),
            0.0,
            1.0,
            &[1.0, 1.0, 0.0, 1.0],
        ),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(64, 64);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &crossing,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut fast,
        &mut vm,
    );
    assert_eq!(raster.tris.len(), 1);
    for tx in 0..2 {
        let (x, y) = (tx * 32, 16);
        assert!(
            !box_interior(&raster.tris[0], x, y, x + 32, y + 4),
            "seam-crossing tile ({tx}, 0) must keep the general path"
        );
    }
    let generic = render_untested(&prog, &generic_state(st), &crossing, 64, 64);
    assert_identical(&fast, &generic);
}

/// `gl_FragCoord.z` and `.w` are packed per quad from the batch vectors; a stale or
/// mis-shifted lane would show up as the wrong channel at either half of the target.
#[test]
pub(super) fn frag_coord_builtins_pack_per_quad() {
    const FS: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(gl_FragCoord.w, gl_FragCoord.z, 0.0, 1.0); }
"#;
    let prog = program(VS_BASIC, FS);
    assert!(prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0);
    assert!(prog.fs.reflection.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0);
    let mut st = state(16, 16);
    st.depth = depth_state();
    // The left half is at w=1, z=-0.5; the right half at w=2, z=0.5 (clip z scaled by w).
    let verts = [
        vertex(-1.0, -1.0, -0.5, 1.0),
        vertex(0.0, -1.0, -0.5, 1.0),
        vertex(0.0, 1.0, -0.5, 1.0),
        vertex(-1.0, -1.0, -0.5, 1.0),
        vertex(0.0, 1.0, -0.5, 1.0),
        vertex(-1.0, 1.0, -0.5, 1.0),
        vertex(0.0, -2.0, 0.5, 2.0),
        vertex(2.0, -2.0, 0.5, 2.0),
        vertex(2.0, 2.0, 0.5, 2.0),
        vertex(0.0, -2.0, 0.5, 2.0),
        vertex(2.0, 2.0, 0.5, 2.0),
        vertex(0.0, 2.0, 0.5, 2.0),
    ];
    let fast = render_untested(&prog, &st, &verts, 16, 16);
    let generic = render_untested(&prog, &generic_state(st), &verts, 16, 16);
    assert_identical(&fast, &generic);
    // 1/w = 1 and 0.5; window z = 0.25 and 0.625.
    assert_eq!(pixel(&fast, 4, 8), [255, 64, 0, 255]);
    assert_eq!(pixel(&fast, 12, 8), [128, 159, 0, 255]);
}

/// A multi-tile base triangle plus one single-tile quad per tile must cover every
/// pixel: a missing (triangle, tile) bin pair would leave its pixels unshaded.
#[test]
pub(super) fn binner_visits_single_and_multi_tile_triangles() {
    let (w, h) = (96u32, 64u32);
    let base = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
    let prog = untested_program();
    let st = state(w, h);
    let mut t = target(w, h);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &base,
        &st,
        &mut t,
    );
    let mut verts = Vec::new();
    let mut probes = Vec::new();
    for ty in 0..2i32 {
        for tx in 0..3i32 {
            let color = [0.0, (tx as f32 + 1.0) / 4.0, (ty as f32 + 1.0) / 2.0, 1.0];
            let (x0, y0) = (tx * 32 + 12, ty * 32 + 12);
            let (x1, y1) = (x0 + 8, y0 + 8);
            let corner = |px: i32, py: i32| varying(clip_x(px, w), clip_y(py, h), 0.0, 1.0, &color);
            for (px, py) in [(x0, y0), (x1, y0), (x1, y1), (x0, y0), (x1, y1), (x0, y1)] {
                verts.push(corner(px, py));
            }
            probes.push((x0 + 4, y0 + 4, color));
        }
    }
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    for y in 0..h as usize {
        for x in 0..w as usize {
            assert_eq!(pixel(&t, x, y)[3], 255, "unshaded pixel ({x}, {y})");
        }
    }
    for (x, y, color) in probes {
        let want = color.map(pack_u8);
        assert_eq!(
            pixel(&t, x as usize, y as usize),
            want,
            "quad at ({x}, {y})"
        );
    }
}

pub(super) const FS_VARY_ALPHA: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(abs(v_color.rgb), v_color.a); }
"#;

pub(super) const FS_VARY_ALPHA_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.25) discard;
    gl_FragColor = vec4(abs(v_color.rgb), v_color.a);
}
"#;

/// `blendFunc(SRC_ALPHA, ONE_MINUS_SRC_ALPHA)`, optionally the separate-alpha form.
pub(super) fn src_alpha_blend(alpha_one: bool) -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: if alpha_one {
            BlendFactor::One
        } else {
            BlendFactor::SrcAlpha
        },
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    }
}

/// `blendFunc(ONE, ONE_MINUS_SRC_ALPHA)` for RGB and alpha.
pub(super) fn premult_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    }
}

/// `blendFunc(ONE, ONE)`: additive blending.
pub(super) fn one_one_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::One,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::One,
        ..BlendState::default()
    }
}

/// `blendFunc(SRC_ALPHA, ONE)`: additive alpha blending, with the alpha pair chosen.
pub(super) fn src_alpha_one_blend(alpha: SrcAlphaOneAlpha) -> BlendState {
    let (src_alpha, dst_alpha) = match alpha {
        SrcAlphaOneAlpha::SrcAlpha => (BlendFactor::SrcAlpha, BlendFactor::One),
        SrcAlphaOneAlpha::One => (BlendFactor::One, BlendFactor::One),
        SrcAlphaOneAlpha::Keep => (BlendFactor::Zero, BlendFactor::One),
    };
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::One,
        src_alpha,
        dst_alpha,
        ..BlendState::default()
    }
}

/// `blendFunc(DST_COLOR, ZERO)`: multiply blending.
pub(super) fn multiply_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::DstColor,
        dst_rgb: BlendFactor::Zero,
        src_alpha: BlendFactor::DstColor,
        dst_alpha: BlendFactor::Zero,
        ..BlendState::default()
    }
}

/// `blendEquation(MIN)` with factors the equation must ignore.
pub(super) fn min_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::One,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::One,
        eq_rgb: BlendEquation::Min,
        eq_alpha: BlendEquation::Min,
        ..BlendState::default()
    }
}

/// `blendEquation(MAX)` with factors the equation must ignore.
pub(super) fn max_blend() -> BlendState {
    BlendState {
        eq_rgb: BlendEquation::Max,
        eq_alpha: BlendEquation::Max,
        ..min_blend()
    }
}

/// `blendFuncSeparate(SRC_ALPHA, ONE_MINUS_SRC_ALPHA, ZERO, ONE)` with `Add`.
pub(super) fn src_alpha_keep_alpha_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::Zero,
        dst_alpha: BlendFactor::One,
        ..BlendState::default()
    }
}

/// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA` `Add`, alpha `ONE`/`ONE_MINUS_SRC_ALPHA`
/// with `ReverseSubtract`, the `rast/blend-separate-func` shape.
pub(super) fn src_alpha_alpha_reverse_blend() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        eq_rgb: BlendEquation::Add,
        eq_alpha: BlendEquation::ReverseSubtract,
        ..BlendState::default()
    }
}

pub(super) fn alpha_program(discard: bool) -> CompiledProgram {
    let fs = if discard {
        FS_VARY_ALPHA_DISCARD
    } else {
        FS_VARY_ALPHA
    };
    let prog = program(VS_VARY, fs);
    assert!(
        prog.fs.reflection.trivial.is_none(),
        "shader must use the VM path"
    );
    prog
}

/// Pixel-aligned translucent quad in clip space, as two triangles.
pub(super) fn translucent_quad(
    w: u32,
    h: u32,
    rect: (i32, i32, i32, i32),
    z: f32,
    color: [f32; 4],
) -> [ClipVertex; 6] {
    let (x0, y0, x1, y1) = rect;
    let corner = |px: i32, py: i32| varying(clip_x(px, w), clip_y(py, h), z, 1.0, &color);
    [
        corner(x0, y0),
        corner(x1, y0),
        corner(x1, y1),
        corner(x0, y0),
        corner(x1, y1),
        corner(x0, y1),
    ]
}

pub(super) fn render_blended(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    clear: [f32; 4],
) -> RenderTarget {
    let mut t = target(w, h);
    t.clear_color(clear, [true; 4], None);
    draw(PrimitiveMode::Triangles, verts, prog, st, &mut t);
    t
}

/// Renders `Lines` with the batched or the per-pixel `shade_one` path.
pub(super) fn render_lines(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    clear: [f32; 4],
    batched: bool,
) -> RenderTarget {
    let mut t = target(w, h);
    t.clear_color(clear, [true; 4], None);
    let mut raster = Rasterizer::new();
    raster.set_line_batching(batched);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Lines,
        verts,
        prog,
        &[],
        &NullSampler,
        st,
        &mut t,
        &mut vm,
    );
    t
}

pub(super) fn assert_pixels_close(a: &RenderTarget, b: &RenderTarget, max_diff: u8) {
    assert_eq!(a.width, b.width);
    assert_eq!(a.height, b.height);
    for y in 0..a.height as usize {
        for x in 0..a.width as usize {
            let (p, q) = (pixel(a, x, y), pixel(b, x, y));
            for c in 0..4 {
                assert!(
                    p[c].abs_diff(q[c]) <= max_diff,
                    "pixel ({x}, {y}) channel {c}: {} vs {}",
                    p[c],
                    q[c]
                );
            }
        }
    }
}

pub(super) fn blend_cases(w: u32, h: u32, color_a: [f32; 4], color_b: [f32; 4]) -> Vec<ClipVertex> {
    let mut verts = Vec::new();
    verts.extend_from_slice(&translucent_quad(w, h, (3, 2, 41, 30), -0.5, color_a));
    verts.extend_from_slice(&translucent_quad(w, h, (20, 10, 66, 47), 0.0, color_b));
    // A third triangle over a partial bottom-right tile, discarded where it is faint.
    verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (50, 25, 69, 49),
        -0.8,
        [0.9, 0.9, 0.1, 0.1],
    ));
    // Out-of-range shader output pins the unclamped formula against the scalar path.
    verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (5, 6, 60, 44),
        -0.2,
        [1.6, -0.4, 0.5, 1.3],
    ));
    verts
}

#[test]
pub(super) fn simd_alpha_blend_matches_scalar_reference_src_alpha() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let color_a = [0.8, 0.1, 0.2, 0.5];
    let color_b = [0.1, 0.6, 0.9, 0.4];
    for alpha_one in [false, true] {
        for discard in [false, true] {
            let funcs = [
                None,
                Some(CompareFunc::Less),
                Some(CompareFunc::Lequal),
                Some(CompareFunc::Always),
            ];
            for func in funcs {
                for force in [false, true] {
                    let prog = alpha_program(discard);
                    let mut st = state(w, h);
                    st.blend = src_alpha_blend(alpha_one);
                    st.force_opaque_alpha = force;
                    if let Some(func) = func {
                        st.depth = DepthState {
                            test_enabled: true,
                            write_mask: true,
                            func,
                            ..DepthState::default()
                        };
                    }
                    assert_ne!(
                        blend_fast_kind(&st, true, 1, true),
                        BlendFastKind::None,
                        "case must exercise the SIMD path: alpha_one={alpha_one} \
                             discard={discard}"
                    );
                    let verts = blend_cases(w, h, color_a, color_b);
                    let fast = render_blended(&prog, &st, &verts, w, h, clear);
                    let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                    assert_pixels_close(&fast, &reference, 0);
                    assert_eq!(fast.depth, reference.depth);
                    // The discarded quad must leave its faint pixels untouched.
                    if discard {
                        assert_eq!(pixel(&fast, 68, 48), pixel(&reference, 68, 48));
                    }
                }
            }
        }
    }
}

#[test]
pub(super) fn simd_alpha_blend_matches_scalar_reference_premultiplied() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.3, 0.2, 0.1, 1.0];
    let verts = blend_cases(w, h, [0.4, 0.1, 0.05, 0.5], [0.05, 0.3, 0.45, 0.4]);
    let prog = alpha_program(false);
    for func in [None, Some(CompareFunc::Less), Some(CompareFunc::Lequal)] {
        for force in [false, true] {
            let mut st = state(w, h);
            st.blend = premult_blend();
            st.force_opaque_alpha = force;
            if let Some(func) = func {
                st.depth = DepthState {
                    test_enabled: true,
                    write_mask: true,
                    func,
                    ..DepthState::default()
                };
            }
            assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
            let fast = render_blended(&prog, &st, &verts, w, h, clear);
            let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
            assert_pixels_close(&fast, &reference, 0);
            assert_eq!(fast.depth, reference.depth);
        }
    }
}

/// Additive, multiply, MIN and MAX must all keep the 4-wide cached flush bit-identical
/// to the scalar `blend_rgba` path, including forced alpha and a depth test.
#[test]
pub(super) fn simd_alpha_blend_matches_scalar_reference_additive_multiply_min_max() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
    let prog = alpha_program(false);
    let kinds = [
        (one_one_blend(), BlendFastKind::OneOne),
        (multiply_blend(), BlendFastKind::Multiply),
        (min_blend(), BlendFastKind::Min),
        (max_blend(), BlendFastKind::Max),
    ];
    for (blend, kind) in kinds {
        for func in [None, Some(CompareFunc::Less), Some(CompareFunc::Lequal)] {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = blend;
                st.force_opaque_alpha = force;
                if let Some(func) = func {
                    st.depth = DepthState {
                        test_enabled: true,
                        write_mask: true,
                        func,
                        ..DepthState::default()
                    };
                }
                assert_eq!(blend_fast_kind(&st, true, 1, true), kind);
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                assert_pixels_close(&fast, &reference, 0);
                assert_eq!(fast.depth, reference.depth);
            }
        }
    }
}

/// Additive `SRC_ALPHA`/`ONE` RGB blending must keep the 4-wide cached flush
/// bit-identical to the scalar `blend_rgba` path for every alpha factor pair.
#[test]
pub(super) fn simd_alpha_blend_matches_scalar_reference_additive_src_alpha_one() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
    let prog = alpha_program(false);
    let alphas = [
        SrcAlphaOneAlpha::SrcAlpha,
        SrcAlphaOneAlpha::One,
        SrcAlphaOneAlpha::Keep,
    ];
    for alpha in alphas {
        let blend = src_alpha_one_blend(alpha);
        for func in [
            None,
            Some(CompareFunc::Less),
            Some(CompareFunc::Lequal),
            Some(CompareFunc::Always),
        ] {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = blend;
                st.force_opaque_alpha = force;
                if let Some(func) = func {
                    st.depth = DepthState {
                        test_enabled: true,
                        write_mask: true,
                        func,
                        ..DepthState::default()
                    };
                }
                assert_eq!(
                    blend_fast_kind(&st, true, 1, true),
                    BlendFastKind::SrcAlphaOne { alpha }
                );
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                assert_pixels_close(&fast, &reference, 0);
                assert_eq!(fast.depth, reference.depth);
            }
        }
    }
    // Negative control: an alpha pair outside the three collapses to the general path.
    let mut other = src_alpha_one_blend(SrcAlphaOneAlpha::One);
    other.dst_alpha = BlendFactor::OneMinusSrcAlpha;
    let mut st = state(w, h);
    st.blend = other;
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
}

/// The two separate-alpha SIMD formulas must stay bit-identical to `blend_rgba`,
/// including a depth test and forced alpha.
#[test]
pub(super) fn simd_alpha_blend_matches_scalar_reference_separate_alpha() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
    let prog = alpha_program(false);
    let kinds = [
        (
            src_alpha_keep_alpha_blend(),
            BlendFastKind::SrcAlphaKeepAlpha,
        ),
        (
            src_alpha_alpha_reverse_blend(),
            BlendFastKind::SrcAlphaAlphaReverse,
        ),
    ];
    for (blend, kind) in kinds {
        for func in [
            None,
            Some(CompareFunc::Less),
            Some(CompareFunc::Lequal),
            Some(CompareFunc::Always),
        ] {
            for force in [false, true] {
                let mut st = state(w, h);
                st.blend = blend;
                st.force_opaque_alpha = force;
                if let Some(func) = func {
                    st.depth = DepthState {
                        test_enabled: true,
                        write_mask: true,
                        func,
                        ..DepthState::default()
                    };
                }
                assert_eq!(blend_fast_kind(&st, true, 1, true), kind);
                let fast = render_blended(&prog, &st, &verts, w, h, clear);
                let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
                assert_pixels_close(&fast, &reference, 0);
                assert_eq!(fast.depth, reference.depth);
            }
        }
    }
}

#[test]
pub(super) fn simd_alpha_blend_preserves_background_on_full_tile() {
    let (w, h) = (64u32, 64u32);
    let clear = [40.0 / 255.0, 80.0 / 255.0, 120.0 / 255.0, 1.0];
    let src = [1.0, 0.0, 0.0, 0.5];
    let prog = alpha_program(false);
    let mut st = state(w, h);
    st.blend = src_alpha_blend(false);
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &src),
        varying(3.0, -1.0, 0.0, 1.0, &src),
        varying(-1.0, 3.0, 0.0, 1.0, &src),
    ];
    // Prove every tile takes the full-tile shortcut that must not skip the load.
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(w, h);
    fast.clear_color(clear, [true; 4], None);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut fast,
        &mut vm,
    );
    assert_eq!(raster.tris.len(), 1);
    let clip = Rect {
        x: 0,
        y: 0,
        w: w as i32,
        h: h as i32,
    };
    for ty in 0..2 {
        for tx in 0..2 {
            let tile = Rect {
                x: tx * 32,
                y: ty * 32,
                w: 32,
                h: 32,
            };
            assert!(
                tri_covers_tile(&raster.tris[0], tile, clip, w as i32, h as i32),
                "tile ({tx}, {ty}) must take the full-tile shortcut"
            );
        }
    }
    let expected = blend_rgba(src, clear, &st.blend).map(pack_u8);
    for (x, y) in [(16usize, 16usize), (48, 16), (16, 48), (48, 48)] {
        assert_eq!(
            pixel(&fast, x, y),
            expected,
            "background lost at ({x}, {y})"
        );
    }
    // A skipped load would blend against black instead of the cleared background.
    assert_ne!(pixel(&fast, 32, 32), [128, 0, 0, 64]);
    let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
    assert_identical(&fast, &reference);
}

#[test]
pub(super) fn non_standard_blend_equation_stays_on_general_path() {
    let (w, h) = (8u32, 8u32);
    let clear = [0.2, 0.4, 0.6, 1.0];
    let src = [0.8, 0.3, 0.1, 0.5];
    let prog = program(VS_BASIC, &fs_const(src));
    let verts = fullscreen(0.0);
    let cases = [
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::ReverseSubtract,
            eq_alpha: BlendEquation::ReverseSubtract,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::Subtract,
            eq_alpha: BlendEquation::Subtract,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::ConstantColor,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::ConstantAlpha,
            dst_alpha: BlendFactor::Zero,
            constant_color: [0.5, 0.25, 0.75, 0.5],
            ..BlendState::default()
        },
    ];
    for blend in cases {
        let mut st = state(w, h);
        st.blend = blend;
        assert_eq!(
            blend_fast_kind(&st, true, 1, true),
            BlendFastKind::None,
            "non-standard blend must stay on the general path"
        );
        let fast = render_blended(&prog, &st, &verts, w, h, clear);
        let expected = blend_rgba(src, clear, &blend).map(pack_u8);
        assert_eq!(pixel(&fast, 4, 4), expected, "blend {blend:?}");
    }
    // The standard families are still recognized, so the check above is meaningful.
    let mut st = state(w, h);
    st.blend = src_alpha_blend(true);
    assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
    st.blend = premult_blend();
    assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
    st.blend = one_one_blend();
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::OneOne);
    st.blend = multiply_blend();
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Multiply);
    // DstAlpha scales alpha exactly like DstColor, so it shares the multiply formula.
    st.blend = BlendState {
        src_alpha: BlendFactor::DstAlpha,
        ..multiply_blend()
    };
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Multiply);
    // `src_a = ONE` is a different alpha formula, so it must stay general.
    st.blend = BlendState {
        src_alpha: BlendFactor::One,
        ..multiply_blend()
    };
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
    st.blend = min_blend();
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Min);
    st.blend = max_blend();
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::Max);
}
