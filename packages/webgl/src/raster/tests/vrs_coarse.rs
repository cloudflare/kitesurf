// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// A `SRC_ALPHA` blend draw takes VRS: the shaded centre is blended with the same 4-wide
/// formula as the per-pixel flush, so only the centre sample differs.
#[test]
pub(super) fn vrs_2x2_activates_on_a_src_alpha_blended_quad() {
    const FS_ALPHA: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb * v_color.rgb, 0.5); }
"#;
    let prog = program(VS_VARY, FS_ALPHA);
    assert!(prog.fs.reflection.trivial.is_none());
    let mut st = state(64, 64);
    st.depth = depth_state();
    st.blend = blend_src_alpha();
    assert!(
        matches!(
            blend_fast_kind(&st, true, 1, true),
            BlendFastKind::SrcAlpha { .. }
        ),
        "the draw must reach the fast blend family"
    );
    let verts = smooth_triangle();
    let exact = render_with_vrs(&prog, &st, &verts, 64, 64, false);
    let vrs = render_with_vrs(&prog, &st, &verts, 64, 64, true);
    assert!(
        covered_mae(&exact, &vrs) > 0.0,
        "VRS must shade quad centres"
    );
    assert_vrs_parity(&exact, &vrs, 34.0);
}

/// The AoS VRS blend must match the per-pixel blend bit for bit for every fast-blend
/// family, including partial quads and forced alpha.
#[test]
pub(super) fn vrs_2x2_fast_blend_matches_per_pixel_exactly() {
    let prog = alpha_program(false);
    let color = [0.8, 0.1, 0.2, 0.5];
    let verts = [
        varying(-1.0, -1.0, -0.25, 1.0, &color),
        varying(1.0, -1.0, -0.25, 1.0, &color),
        varying(-1.0, 1.0, -0.25, 1.0, &color),
    ];
    let blends = [
        src_alpha_blend(false),
        src_alpha_blend(true),
        premult_blend(),
        one_one_blend(),
        src_alpha_one_blend(SrcAlphaOneAlpha::SrcAlpha),
        src_alpha_one_blend(SrcAlphaOneAlpha::One),
        src_alpha_one_blend(SrcAlphaOneAlpha::Keep),
        multiply_blend(),
        min_blend(),
        max_blend(),
        src_alpha_keep_alpha_blend(),
        src_alpha_alpha_reverse_blend(),
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::Subtract,
            eq_alpha: BlendEquation::Add,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::ReverseSubtract,
            eq_alpha: BlendEquation::Add,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::ConstantAlpha,
            dst_rgb: BlendFactor::OneMinusConstantAlpha,
            src_alpha: BlendFactor::ConstantAlpha,
            dst_alpha: BlendFactor::OneMinusConstantAlpha,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::Add,
            constant_color: [0.65, 0.35, 0.85, 0.55],
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcColor,
            dst_rgb: BlendFactor::OneMinusSrcColor,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::Subtract,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::ConstantColor,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusConstantAlpha,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::ReverseSubtract,
            constant_color: [0.3, 0.7, 0.5, 0.4],
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::OneMinusSrcColor,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcColor,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::Add,
            ..BlendState::default()
        },
    ];
    for blend in blends {
        for force in [false, true] {
            let mut st = state(32, 32);
            st.depth = depth_state();
            st.blend = blend;
            st.force_opaque_alpha = force;
            assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
            let exact = render_with_sampler(&prog, &st, &verts, 32, 32, false, &NullSampler).0;
            let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 32, 32, true, &NullSampler);
            assert!(pushed > 0, "the draw must queue VRS quad centres");
            assert_identical(&exact, &vrs);
        }
    }
}

/// The opaque VRS flush packs a slot's four centres at once and must stay bit-identical
/// to the per-pixel path for a constant-colour triangle.
#[test]
pub(super) fn vrs_2x2_opaque_constant_color_matches_per_pixel_exactly() {
    let prog = alpha_program(false);
    let color = [0.8, 0.1, 0.2, 1.0];
    let verts = [
        varying(-1.0, -1.0, -0.25, 1.0, &color),
        varying(1.0, -1.0, -0.25, 1.0, &color),
        varying(-1.0, 1.0, -0.25, 1.0, &color),
    ];
    let mut st = state(32, 32);
    st.depth = depth_state();
    let exact = render_with_sampler(&prog, &st, &verts, 32, 32, false, &NullSampler).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 32, 32, true, &NullSampler);
    assert!(pushed > 0, "the draw must queue VRS quad centres");
    assert_identical(&exact, &vrs);
}

/// Overlapping translucent depth-tested quads must blend in draw order through the
/// early-Z fast-blend walk, matching the generic per-pixel path exactly.
#[test]
pub(super) fn blend_zless_overlapping_translucent_quads_match_generic() {
    let (w, h) = (64u32, 64u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let prog = alpha_program(false);
    let quads = [
        ((2, 2, 40, 38), -0.6, [0.9, 0.2, 0.1, 0.6]),
        ((10, 6, 52, 44), -0.3, [0.1, 0.8, 0.2, 0.5]),
        ((20, 12, 60, 50), 0.0, [0.2, 0.3, 0.9, 0.7]),
        ((6, 20, 46, 58), 0.3, [0.8, 0.7, 0.1, 0.4]),
        ((24, 4, 58, 40), -0.1, [0.3, 0.9, 0.8, 0.6]),
        ((4, 10, 50, 56), 0.2, [0.9, 0.9, 0.9, 0.35]),
    ];
    let mut verts = Vec::new();
    for (rect, z, color) in quads {
        verts.extend_from_slice(&translucent_quad(w, h, rect, z, color));
    }
    for write_mask in [false, true] {
        for func in [CompareFunc::Less, CompareFunc::Lequal] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: true,
                write_mask,
                func,
                ..DepthState::default()
            };
            st.blend = src_alpha_blend(false);
            assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
            let generic = generic_state(st);
            assert_eq!(
                blend_fast_kind(&generic, true, 1, true),
                BlendFastKind::None
            );
            let fast = render_blended(&prog, &st, &verts, w, h, clear);
            let reference = render_blended(&prog, &generic, &verts, w, h, clear);
            assert_identical(&fast, &reference);
        }
    }
}

/// An explicit `dFdx`/`dFdy` shader disables VRS: a quad-centre lane spacing distorts
/// per-quad derivative values, so the draw takes the per-pixel path.
#[test]
pub(super) fn vrs_2x2_skips_explicit_derivative_shaders() {
    const FS_DERIV: &str = r#"
#extension GL_OES_standard_derivatives : enable
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec2 d = dFdx(v_uv) + dFdy(v_uv);
    gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb + d.x, 1.0);
}
"#;
    let prog = program(VS_UV, FS_DERIV);
    assert!(prog.fs.uses_explicit_derivatives(), "dFdx must be detected");
    assert!(prog.fs.reflection.needs_quad_neighbours);
    let tex = rgba_texture(64, 64, true);
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        mip_filter: MipFilterMode::Linear,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
    assert_eq!(pushed, 0, "explicit derivatives must disable VRS");
    assert_identical(&exact, &vrs);
}

/// A mipmapped textured program plus its texture: the coarse packing, a VM shader, and
/// the opaque depth path, which is the shape both VRS tests below need.
pub(super) fn vrs_coarse_scene(w: u32, h: u32) -> (CompiledProgram, Texture, DrawState) {
    const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec2 uv = v_uv + vec2(v_uv.y * 0.01, 0.0);
    gl_FragColor = vec4(texture2D(u_tex, uv).rgb * 0.75, 1.0);
}
"#;
    let prog = program(VS_UV, FS_TEX);
    assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
    let tex = rgba_texture(128, 128, true);
    let mut st = state(w, h);
    st.depth = depth_state();
    (prog, tex, st)
}

/// Binds the coarse scene's mipmapped texture to unit 0 and proves it selects the
/// 4x4 super-quad packing.
pub(super) fn coarse_samplers(tex: &Texture) -> BoundSamplers<'_> {
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, tex, sampler));
    assert!(
        bound.any_mip_or_dual_filter(),
        "a mip chain needs the coarse packing"
    );
    bound
}

/// An axis-aligned `size`-pixel quad whose top-left pixel is `(x0, y0)` at clip depth `z`.
pub(super) fn span_quad(
    verts: &mut Vec<ClipVertex>,
    x0: f32,
    y0: f32,
    size: f32,
    z: f32,
    w: u32,
    h: u32,
) {
    let corner = |x: f32, y: f32| {
        let u = (x - clip_sx(x0, w)) / (clip_sx(x0 + size, w) - clip_sx(x0, w));
        let v = (y - clip_sy(y0, h)) / (clip_sy(y0 + size, h) - clip_sy(y0, h));
        varying(x, y, z, 1.0, &[u, v])
    };
    let (xa, xb) = (clip_sx(x0, w), clip_sx(x0 + size, w));
    let (ya, yb) = (clip_sy(y0, h), clip_sy(y0 + size, h));
    verts.extend_from_slice(&[
        corner(xa, yb),
        corner(xb, yb),
        corner(xb, ya),
        corner(xa, yb),
        corner(xb, ya),
        corner(xa, ya),
    ]);
}

/// The 8x8 bound rejects a fully occluded coarse-VRS draw before any super-quad walk:
/// the back draw pushes no quad centres and the framebuffer stays bit-identical.
#[test]
pub(super) fn vrs_coarse_hiz_rejects_a_fully_occluded_draw() {
    let (prog, tex, st) = vrs_coarse_scene(64, 64);
    let bound = coarse_samplers(&tex);
    // Three coincident quads keep every tile's bin above the four-triangle Hi-Z threshold.
    let quads = |z: f32| {
        let mut v = Vec::new();
        for _ in 0..3 {
            span_quad(&mut v, 0.0, 0.0, 64.0, z, 64, 64);
        }
        v
    };
    let front = quads(-0.6); // window depth 0.2
    let back = quads(0.6); // window depth 0.8
    let render = |vrs: bool| -> (RenderTarget, usize, usize, usize, usize) {
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &bound,
            &st,
            &mut t,
            &mut vm,
        );
        raster.set_vrs_2x2(vrs);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &back,
            &prog,
            &[],
            &bound,
            &st,
            &mut t,
            &mut vm,
        );
        (
            t,
            raster.vrs_quads_pushed,
            raster.vrs_sub_quads,
            raster.cache.hiz_skips,
            raster.hiz_tiles_skipped,
        )
    };
    let (exact, exact_pushed, _, _, _) = render(false);
    let (vrs, pushed, subs, skips, tiles_skipped) = render(true);
    assert_eq!(
        pushed, 0,
        "the 8x8 bound must reject every super-quad of the occluded draw"
    );
    assert_eq!(exact_pushed, 0, "the per-quad path must reject it too");
    assert_eq!(
        subs, 0,
        "a rejected block must cost no sub-quad edge or depth work"
    );
    // The persisted whole-tile bound may reject the draw before the per-block walk.
    assert!(
        skips > 0 || tiles_skipped > 0,
        "the reject must come from the 8x8 bound, not an empty bin"
    );
    assert_identical(&exact, &vrs);

    // Negative control: the same coarse draw in front of the bound cannot be rejected,
    // so it must walk and push its super-quads. Without the bound the count is not zero.
    let mut t = target(64, 64);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &front,
        &prog,
        &[],
        &bound,
        &st,
        &mut t,
        &mut vm,
    );
    raster.set_vrs_2x2(true);
    let near = quads(-0.9); // window depth 0.05, in front of the stored 0.2
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &near,
        &prog,
        &[],
        &bound,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.vrs_quads_pushed > 0,
        "a nearer draw must walk its super-quads"
    );
    assert!(
        raster.vrs_sub_quads > 0,
        "a nearer draw must evaluate sub-quads"
    );
}

/// A tile that mixes 5x5 triangles with large ones switches packing between them without
/// dropping the batch: the small ones stay per-quad, the large ones stay coarse, and the
/// frame keeps VRS parity. The 24x24 quad leaves a partial super-quad group queued, so a
/// missing flush on the next mode switch would punch a visible hole.
#[test]
pub(super) fn vrs_coarse_mixes_small_and_large_triangles_in_one_tile() {
    let (prog, tex, st) = vrs_coarse_scene(32, 32);
    let bound = coarse_samplers(&tex);
    let mut verts = Vec::new();
    // A 4x-screen quad covers the whole 32x32 tile with both triangles, so the coarse
    // walk takes the provably interior branch and leaves no partial group queued.
    let mut big = Vec::new();
    span_quad(&mut big, -32.0, -32.0, 96.0, 0.5, 32, 32);
    verts.extend_from_slice(&big);
    span_quad(&mut verts, 2.0, 2.0, 5.0, -0.5, 32, 32);
    // A 24x24 box holding a 2-pixel sliver: the coarse walk pushes exactly one group, so
    // four super-quad centres are still queued when the next small triangle arrives.
    let (sx0, sy0) = (clip_sx(2.0, 32), clip_sy(2.0, 32));
    let (sx1, sy1) = (clip_sx(26.0, 32), clip_sy(26.2, 32));
    verts.extend_from_slice(&[
        varying(sx0, sy0, 0.4, 1.0, &[0.0, 0.0]),
        varying(sx1, sy0, 0.4, 1.0, &[1.0, 0.0]),
        varying(sx0, sy1, 0.4, 1.0, &[0.0, 1.0]),
    ]);
    span_quad(&mut verts, 9.0, 2.0, 5.0, -0.5, 32, 32);
    span_quad(&mut verts, 16.0, 2.0, 5.0, -0.5, 32, 32);
    span_quad(&mut verts, 23.0, 2.0, 5.0, -0.5, 32, 32);
    let render = |vrs: bool| -> (RenderTarget, usize) {
        let mut t = target(32, 32);
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        // Keep the caller's order so a large triangle is followed by a small one, which
        // is the transition that must flush the queued super-quad group.
        raster.set_front_to_back_sort(false);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &bound,
            &st,
            &mut t,
            &mut vm,
        );
        (t, raster.vrs_quads_pushed)
    };
    let (exact, exact_pushed) = render(false);
    let (vrs, pushed) = render(true);
    assert_eq!(exact_pushed, 0, "the per-quad path pushes no VRS centres");
    assert!(
        pushed >= 4,
        "the large triangles must still take the coarse walk"
    );
    assert_vrs_parity(&exact, &vrs, 34.0);
}

/// Axis-aligned `size`-pixel quad at screen `(x0, y0)` with per-corner clip `w` and UVs, as
/// two triangles in `[TL, TR, BR, BL]` corner order.
#[allow(clippy::too_many_arguments)]
fn uv_span_quad(
    x0: f32,
    y0: f32,
    size: f32,
    w: u32,
    h: u32,
    ws: [f32; 4],
    uv: [(f32, f32); 4],
) -> [ClipVertex; 6] {
    let corners = [
        (x0, y0),
        (x0 + size, y0),
        (x0 + size, y0 + size),
        (x0, y0 + size),
    ];
    let vert = |i: usize| {
        let (sx, sy) = corners[i];
        let wc = ws[i];
        varying(
            clip_sx(sx, w) * wc,
            clip_sy(sy, h) * wc,
            0.0,
            wc,
            &[uv[i].0, uv[i].1],
        )
    };
    let (tl, tr, br, bl) = (vert(0), vert(1), vert(2), vert(3));
    [tl, tr, br, tl, br, bl]
}

/// Renders one triangle draw and returns the target plus VRS quad and sub-quad counts.
#[allow(clippy::too_many_arguments)]
fn render_tight_vrs(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    vrs: bool,
    samplers: &dyn TextureSampler,
) -> (RenderTarget, usize, usize) {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    raster.set_vrs_2x2(vrs);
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
    (t, raster.vrs_quads_pushed, raster.vrs_sub_quads)
}

/// A mipmapped `texture2D(u_tex, v_uv)` shader on one varying UV pair keeps tight 2x2 VRS
/// (no coarse sub-quads) on small and large perspective and affine triangles.
#[test]
pub(super) fn vrs_varying_uv_uses_tight_vrs_and_matches_exact_mips() {
    const FS_TIGHT: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
    let prog = program(VS_UV, FS_TIGHT);
    assert_eq!(prog.fs.reflection.vrs_uv_slots, Some((0, 1)));
    assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
    let tex = rgba_texture(128, 128, true);
    let bound = coarse_samplers(&tex);
    let (w, h) = (32u32, 32u32);
    let uv = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let cases = [
        ("small affine", 8.0, 8.0, 6.0, [1.0, 1.0, 1.0, 1.0]),
        ("large affine", 0.0, 0.0, 32.0, [1.0, 1.0, 1.0, 1.0]),
        ("small perspective", 8.0, 8.0, 6.0, [1.0, 2.0, 3.0, 1.5]),
        ("large perspective", 0.0, 0.0, 32.0, [1.0, 2.0, 3.0, 1.5]),
    ];
    for (name, x0, y0, size, ws) in cases {
        let verts = uv_span_quad(x0, y0, size, w, h, ws, uv);
        for depth_tested in [true, false] {
            let mut st = state(w, h);
            if depth_tested {
                st.depth = depth_state();
            }
            let (exact, exact_pushed, exact_sub) =
                render_tight_vrs(&prog, &st, &verts, w, h, false, &bound);
            assert_eq!(
                exact_pushed, 0,
                "{name} depth_tested={depth_tested}: exact path pushed VRS quads"
            );
            assert_eq!(
                exact_sub, 0,
                "{name} depth_tested={depth_tested}: exact sub-quads"
            );
            let (vrs, pushed, sub) = render_tight_vrs(&prog, &st, &verts, w, h, true, &bound);
            assert!(
                pushed > 0,
                "{name} depth_tested={depth_tested}: no VRS quads pushed"
            );
            assert_eq!(
                sub, 0,
                "{name} depth_tested={depth_tested}: coarse VRS ran instead of tight VRS"
            );
            assert_vrs_parity(&exact, &vrs, 34.0);
        }
    }
}

/// Negative control: a computed UV, two distinct varying UVs, a cube lookup, and a flat UV
/// varying all decline the analytic gradient path.
#[test]
pub(super) fn vrs_uv_slots_rejects_computed_multi_uv_and_cube() {
    const FS_COMPUTED: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv * 2.0).rgb, 1.0); }
"#;
    assert_eq!(program(VS_UV, FS_COMPUTED).fs.reflection.vrs_uv_slots, None);

    const VS_TWO: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv0;
varying vec2 v_uv1;
void main() {
    v_uv0 = a_uv;
    v_uv1 = a_uv * 0.5;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
    const FS_TWO: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv0;
varying vec2 v_uv1;
void main() {
    vec3 a = texture2D(u_tex, v_uv0).rgb;
    vec3 b = texture2D(u_tex, v_uv1).rgb;
    gl_FragColor = vec4(a + b, 1.0);
}
"#;
    assert_eq!(program(VS_TWO, FS_TWO).fs.reflection.vrs_uv_slots, None);

    const VS_CUBE: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_dir;
varying vec3 v_dir;
void main() { v_dir = a_dir; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_CUBE: &str = r#"
precision highp float;
uniform samplerCube u_cube;
varying vec3 v_dir;
void main() { gl_FragColor = textureCube(u_cube, v_dir); }
"#;
    assert_eq!(program(VS_CUBE, FS_CUBE).fs.reflection.vrs_uv_slots, None);

    const VS_FLAT: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec2 a_uv;
flat out vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_FLAT: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
flat in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = texture(u_tex, v_uv); }
"#;
    let flat = compile_and_link(VS_FLAT, FS_FLAT, GlApi::WebGl2, &[]).expect("flat links");
    assert_eq!(flat.fs.reflection.vrs_uv_slots, None);
}

/// Throughput probe for the mipmapped textured + `SRC_ALPHA` blend shape: exact versus
/// balanced on a 512x512 full-screen quad. Ignored by default because it is a timing run.
#[test]
#[ignore = "throughput measurement; run with --ignored --nocapture"]
pub(super) fn vrs_textured_blend_throughput() {
    use std::time::Instant;
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 0.5); }
"#;
    const FS_HEAVY: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec3 c = texture2D(u_tex, v_uv).rgb;
    float x = v_uv.x + c.r;
    x = sin(x * 1.13 + 0.01); x = sin(x * 1.13 + 0.02);
    x = sin(x * 1.13 + 0.03); x = sin(x * 1.13 + 0.04);
    x = sin(x * 1.13 + 0.05); x = sin(x * 1.13 + 0.06);
    x = sin(x * 1.13 + 0.07); x = sin(x * 1.13 + 0.08);
    x = sin(x * 1.13 + 0.09); x = sin(x * 1.13 + 0.10);
    x = sin(x * 1.13 + 0.11); x = sin(x * 1.13 + 0.12);
    x = sin(x * 1.13 + 0.13); x = sin(x * 1.13 + 0.14);
    x = sin(x * 1.13 + 0.15); x = sin(x * 1.13 + 0.16);
    x = sin(x * 1.13 + 0.17); x = sin(x * 1.13 + 0.18);
    x = sin(x * 1.13 + 0.19); x = sin(x * 1.13 + 0.20);
    x = sin(x * 1.13 + 0.21); x = sin(x * 1.13 + 0.22);
    x = sin(x * 1.13 + 0.23); x = sin(x * 1.13 + 0.24);
    x = sin(x * 1.13 + 0.25); x = sin(x * 1.13 + 0.26);
    x = sin(x * 1.13 + 0.27); x = sin(x * 1.13 + 0.28);
    x = sin(x * 1.13 + 0.29); x = sin(x * 1.13 + 0.30);
    x = sin(x * 1.13 + 0.31); x = sin(x * 1.13 + 0.32);
    gl_FragColor = vec4(c * (0.5 + 0.5 * x), 0.5);
}
"#;
    let tex = rgba_texture(256, 256, true);
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    let mut st = state(512, 512);
    st.depth = depth_state();
    st.blend = blend_src_alpha();
    let verts = uv_quad();
    let frames = 10;
    let time = |src: &str, vrs: bool| -> (f64, [u8; 4]) {
        let prog = program(VS_UV, src);
        let mut t = target(512, 512);
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        let mut vm = ShaderVm::new();
        for _ in 0..2 {
            t.clear_depth(1.0, true, None);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &[],
                &bound,
                &st,
                &mut t,
                &mut vm,
            );
        }
        let start = Instant::now();
        for _ in 0..frames {
            t.clear_depth(1.0, true, None);
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &[],
                &bound,
                &st,
                &mut t,
                &mut vm,
            );
        }
        (
            start.elapsed().as_secs_f64() * 1000.0 / frames as f64,
            pixel(&t, 256, 256),
        )
    };
    for (name, src) in [("1-tap", FS), ("32-sin", FS_HEAVY)] {
        let (exact, ep) = time(src, false);
        let (balanced, bp) = time(src, true);
        println!(
            "512x512 mipmapped textured SrcAlpha {name}: exact {exact:.2} ms/frame, \
                 balanced {balanced:.2} ms/frame, speedup {:.2}x (centre {ep:?} vs {bp:?})",
            exact / balanced
        );
    }
}

/// Renders one triangle draw, optionally forcing the VM to shade the reference.
pub(super) fn render_program(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    force_vm: bool,
) -> RenderTarget {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    raster.set_force_vm(force_vm);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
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

pub(super) fn depth_color_quad() -> [ClipVertex; 6] {
    [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, -1.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(1.0, 1.0, 0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, 1.0, 0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(-1.0, 1.0, 0.5, 1.0, &[1.0, 1.0, 0.0, 1.0]),
    ]
}

#[test]
pub(super) fn native_varying_color_opaque_is_bit_identical_to_the_vm() {
    let prog = varying_program();
    assert!(matches!(
        prog.fs.reflection.trivial,
        Some(TrivialFragment::VaryingColor { .. })
    ));
    let mut st = state(96, 96);
    st.depth = depth_state();
    let verts = depth_color_quad();
    let native = render_program(&prog, &st, &verts, 96, 96, false);
    let vm = render_program(&prog, &st, &verts, 96, 96, true);
    assert_identical(&native, &vm);
}

#[test]
pub(super) fn native_varying_color_alpha_blend_is_bit_identical_to_the_vm() {
    let prog = varying_program();
    let mut st = state(96, 96);
    st.depth = depth_state();
    st.blend = blend_src_alpha();
    let mut verts = depth_color_quad();
    for v in &mut verts {
        v.varyings[3] = 0.5;
    }
    let native = render_program(&prog, &st, &verts, 96, 96, false);
    let vm = render_program(&prog, &st, &verts, 96, 96, true);
    assert_identical(&native, &vm);
}
