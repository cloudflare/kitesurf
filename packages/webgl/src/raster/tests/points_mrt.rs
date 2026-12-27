// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
pub(super) fn frag_depth_is_per_lane_across_one_batch() {
    // The written depth varies with the fragment's x, so lanes must not share a value.
    let fs = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
void main() {
    gl_FragDepthEXT = gl_FragCoord.x < 4.5 ? 0.1 : 0.9;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
    let prog = program(VS_BASIC, fs);
    assert!(prog.fs.reflection.writes_frag_depth);
    let mut st = state(8, 8);
    st.depth = depth_state();
    let mut t = target(8, 8);
    t.clear_depth(0.5, true, None);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut t,
    );
    let depth = t.depth.as_ref().expect("depth buffer");
    for x in 0..8usize {
        let expected_depth = if x < 4 { 0.1 } else { 0.5 };
        assert!(
            (depth[4 * 8 + x] - expected_depth).abs() < 1e-6,
            "column {x} wrote {}",
            depth[4 * 8 + x]
        );
        let expected = if x < 4 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 0, 0]
        };
        assert_eq!(pixel(&t, x, 4), expected, "column {x}");
    }
}

#[test]
pub(super) fn srgb_target_encodes_while_a_linear_target_packs() {
    let prog = program(VS_BASIC, &fs_const([0.21586, 0.21586, 0.21586, 1.0]));
    let st = state(4, 4);
    let mut linear = RenderTarget::new(4, 4, false, false).expect("target");
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut linear,
    );
    assert_eq!(pixel(&linear, 1, 1), [55, 55, 55, 255]);
    let mut srgb =
        RenderTarget::with_colors(4, 4, &[ColorFormat::Srgb8Alpha8], false, false).expect("target");
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut srgb,
    );
    assert_eq!(pixel(&srgb, 1, 1), [128, 128, 128, 255]);
}

pub(super) fn replace_stencil() -> StencilState {
    let face = StencilFace {
        func: CompareFunc::Always,
        ref_val: 1,
        zpass: StencilOp::Replace,
        ..StencilFace::default()
    };
    StencilState {
        enabled: true,
        front: face,
        back: face,
    }
}

pub(super) fn equal_stencil() -> StencilState {
    let face = StencilFace {
        func: CompareFunc::Equal,
        ref_val: 1,
        ..StencilFace::default()
    };
    StencilState {
        enabled: true,
        front: face,
        back: face,
    }
}

#[test]
pub(super) fn stencil_only_pass_then_stencil_tested_draw() {
    let red = red();
    let green = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 1.0]));
    let mut st = state(8, 8);
    st.stencil = replace_stencil();
    st.color_mask = [false; 4];
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &left_half_quad(),
        &red,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 1, 4), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0]);
    let stencil = t.stencil.as_ref().expect("stencil buffer");
    assert_eq!(stencil[4 * 8 + 1], 1);
    assert_eq!(stencil[4 * 8 + 6], 0);

    st.color_mask = [true; 4];
    st.stencil = equal_stencil();
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &green,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 1, 4), [0, 255, 0, 255]);
    assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0]);
}

#[test]
pub(super) fn discard_skips_color_and_depth() {
    let fs = r#"
precision highp float;
void main() {
    if (gl_FragCoord.x < 4.5) discard;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
    let prog = program(VS_BASIC, fs);
    assert!(prog.fs.reflection.uses_discard);
    let mut st = state(8, 8);
    st.depth = depth_state();
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 1, 4), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 6, 4), [255, 0, 0, 255]);
    let depth = t.depth.as_ref().expect("depth buffer");
    assert_eq!(depth[4 * 8 + 1], 1.0);
    assert!((depth[4 * 8 + 6] - 0.5).abs() < 1e-6);
}

pub(super) const VS_P: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in float a_p;
out float v_p;
void main() { v_p = a_p; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const VS_P_FLAT: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in float a_p;
flat out float v_p;
void main() { v_p = a_p; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const FS_P: &str = r#"#version 300 es
precision highp float;
in float v_p;
out vec4 fragColor;
void main() { fragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;

pub(super) const FS_P_FLAT: &str = r#"#version 300 es
precision highp float;
flat in float v_p;
out vec4 fragColor;
void main() { fragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;

#[test]
pub(super) fn perspective_correct_and_flat_varyings() {
    let smooth = program2(VS_P, FS_P);
    let flat = program2(VS_P_FLAT, FS_P_FLAT);
    assert_eq!(smooth.total_varying_slots, 1);
    assert_eq!(smooth.flat_varying_mask, 0);
    assert_eq!(flat.flat_varying_mask & 1, 1);

    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0]),
        varying(3.0, -3.0, 0.0, 3.0, &[0.0]),
        varying(-3.0, 3.0, 0.0, 3.0, &[0.0]),
    ];
    let st = state(8, 8);
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &verts, &smooth, &st, &mut t);
    // Barycentrics at (2.5, 3.5): 0.125 / 0.5625 / 0.3125 with 1/w = 1, 1/3, 1/3.
    let expect = (0.125f32 / (0.125 + 0.875 / 3.0) * 255.0).round() as i32;
    let actual = pixel(&t, 2, 3);
    assert!(
        (actual[0] as i32 - expect).abs() <= 1,
        "smooth = {actual:?}, expected {expect}"
    );
    assert_eq!(actual[3], 255);

    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &verts, &flat, &st, &mut t);
    // Provoking vertex is the third, whose v_p is 0.
    assert_eq!(pixel(&t, 2, 3), [0, 0, 0, 255]);
    assert_eq!(pixel(&t, 7, 7), [0, 0, 0, 0]);
}

#[test]
pub(super) fn points_use_point_size_and_point_coord() {
    let fs = r#"
precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }
"#;
    let prog = program(VS_BASIC, fs);
    let st = state(8, 8);
    let mut t = target(8, 8);
    let mut p = vertex(0.0, 0.0, 0.0, 1.0);
    p.point_size = 4.0;
    draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
    let corner = pixel(&t, 2, 2);
    assert_eq!(corner[0], 32);
    assert_eq!(corner[1], 32);
    let far = pixel(&t, 5, 5);
    assert_eq!(far[0], 223);
    assert_eq!(far[1], 223);
    assert_eq!(pixel(&t, 1, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 6, 6), [0, 0, 0, 0]);
}

/// `gl_PointSize` clamps to the advertised aliased range `[1, 1024]`, so a huge size
/// cannot exceed the reported maximum and a zero size still covers one pixel.
#[test]
pub(super) fn point_size_clamps_to_the_aliased_range() {
    let prog = red();
    let st = state(128, 128);
    let drawn = [255, 0, 0, 255];
    let clear = [0, 0, 0, 0];
    let point = |size: f32| {
        let mut p = vertex(0.0, 0.0, 0.0, 1.0);
        p.point_size = size;
        p
    };

    // A huge size clamps to 1024 px, which covers this whole 128x128 target.
    let mut t = target(128, 128);
    draw(PrimitiveMode::Points, &[point(1e6)], &prog, &st, &mut t);
    for y in [0usize, 64, 127] {
        for x in [0usize, 64, 127] {
            assert_eq!(pixel(&t, x, y), drawn, "clamped point at ({x}, {y})");
        }
    }

    // Negative control: sizes above the old 64 px cap keep their exact box (14..114).
    let mut t = target(128, 128);
    draw(PrimitiveMode::Points, &[point(100.0)], &prog, &st, &mut t);
    for y in [14usize, 64, 113] {
        for x in [14usize, 64, 113] {
            assert_eq!(pixel(&t, x, y), drawn, "100px point at ({x}, {y})");
        }
    }
    assert_eq!(pixel(&t, 13, 64), clear);
    assert_eq!(pixel(&t, 114, 64), clear);
    assert_eq!(pixel(&t, 64, 13), clear);
    assert_eq!(pixel(&t, 64, 114), clear);

    // Sizes at or below zero clamp up to the one-pixel minimum.
    for size in [0.0, -3.0] {
        let mut t = target(128, 128);
        draw(PrimitiveMode::Points, &[point(size)], &prog, &st, &mut t);
        assert_eq!(
            pixel(&t, 63, 63),
            drawn,
            "size {size} must clamp to one pixel"
        );
        assert_eq!(pixel(&t, 64, 64), clear, "size {size} must not grow");
    }

    // Negative control: a size inside the range keeps its exact 2x2 extent.
    let mut t = target(128, 128);
    draw(PrimitiveMode::Points, &[point(2.0)], &prog, &st, &mut t);
    for y in 63..=64usize {
        for x in 63..=64usize {
            assert_eq!(pixel(&t, x, y), drawn, "2px point at ({x}, {y})");
        }
    }
    assert_eq!(pixel(&t, 62, 62), clear);
    assert_eq!(pixel(&t, 65, 65), clear);
}

/// A sprite wider than the cached point-coordinate columns must still compute each
/// column's `gl_PointCoord.x` instead of reusing a wrapped cached lane.
#[test]
pub(super) fn large_point_coord_matches_per_pixel_reference() {
    let prog = program(
        VS_BASIC,
        "precision highp float;\nvoid main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }",
    );
    let st = state(128, 128);
    let mut p = vertex(0.0, 0.0, 0.0, 1.0);
    p.point_size = 100.0;
    let mut actual = target(128, 128);
    let mut expected = target(128, 128);
    draw(PrimitiveMode::Points, &[p], &prog, &st, &mut actual);
    reference_points(&[p], &st, &mut expected, PointShader::Coord);
    assert_same_target(&actual, &expected, "large pointcoord");
    assert_eq!(pixel(&actual, 14, 14)[0], 1);
    assert_eq!(pixel(&actual, 78, 64)[0], 164);
    assert_eq!(pixel(&actual, 113, 113)[0], 254);
}

/// Points past `z = w` are clipped like triangles and lines, not splatted at depth 1.0.
#[test]
pub(super) fn far_plane_clips_points() {
    let prog = red();
    let st = state(8, 8);
    let drawn = [255, 0, 0, 255];
    let clear = [0, 0, 0, 0];
    let point = |z: f32| {
        let mut p = vertex(0.0, 0.0, z, 1.0);
        p.point_size = 4.0;
        p
    };
    let mut t = target(8, 8);
    draw(PrimitiveMode::Points, &[point(0.5)], &prog, &st, &mut t);
    assert_eq!(pixel(&t, 3, 3), drawn, "in-frustum point draws");
    let mut t = target(8, 8);
    draw(PrimitiveMode::Points, &[point(2.0)], &prog, &st, &mut t);
    for y in 0..8usize {
        for x in 0..8usize {
            assert_eq!(
                pixel(&t, x, y),
                clear,
                "pixel ({x}, {y}) past the far plane"
            );
        }
    }
}

/// Fragment patterns the batched point path is checked against, mirrored exactly by the
/// per-pixel reference below.
#[derive(Clone, Copy)]
pub(super) enum PointShader {
    Coord,
    Const([f32; 4]),
    CircleDiscard,
}

impl PointShader {
    fn color(self, pc: [f32; 2]) -> [f32; 4] {
        match self {
            PointShader::Coord => [pc[0], pc[1], 0.0, 1.0],
            PointShader::Const(c) => c,
            PointShader::CircleDiscard => [pc[0], pc[1], 0.5, 1.0],
        }
    }

    fn discards(self, pc: [f32; 2]) -> bool {
        match self {
            PointShader::CircleDiscard => {
                let dx = pc[0] - 0.5;
                let dy = pc[1] - 0.5;
                (dx * dx + dy * dy).sqrt() > 0.5
            }
            _ => false,
        }
    }

    fn uses_discard(self) -> bool {
        matches!(self, PointShader::CircleDiscard)
    }
}

/// The removed per-pixel loop: one `test_pixel`/`write_pixel` per point pixel.
pub(super) fn reference_points(
    verts: &[ClipVertex],
    st: &DrawState,
    t: &mut RenderTarget,
    shader: PointShader,
) {
    let Some(clip) = clip_rect(st, t) else { return };
    let count = effective_color_outputs(1, st, t);
    for v in verts {
        if !(v.clip[3] > 0.0 && v.clip[2] + v.clip[3] >= 0.0 && v.clip[2] <= v.clip[3]) {
            continue;
        }
        let Some((pos, depth, _inv_w)) = project_clip(v.clip, st, t.height as f32) else {
            continue;
        };
        let size = v.point_size;
        if !size.is_finite() {
            continue;
        }
        let size = size.clamp(1.0, MAX_POINT_SIZE);
        let left = pos[0] - size * 0.5;
        let top = pos[1] - size * 0.5;
        let x0 = ((left - 0.5).ceil() as i32).clamp(clip.x, clip.x + clip.w);
        let x1 = ((left + size - 0.5).ceil() as i32).clamp(clip.x, clip.x + clip.w);
        let y0 = ((top - 0.5).ceil() as i32).clamp(clip.y, clip.y + clip.h);
        let y1 = ((top + size - 0.5).ceil() as i32).clamp(clip.y, clip.y + clip.h);
        let z = sanitize_depth(depth);
        let discard = shader.uses_discard();
        for py in y0..y1 {
            for px in x0..x1 {
                let pc = [
                    (px as f32 + 0.5 - left) / size,
                    (py as f32 + 0.5 - top) / size,
                ];
                let idx = py as usize * t.width as usize + px as usize;
                if !discard && !test_pixel(st, t, idx, z, true) {
                    continue;
                }
                if discard && shader.discards(pc) {
                    continue;
                }
                if discard && !test_pixel(st, t, idx, z, true) {
                    continue;
                }
                let mut colors = NO_COLORS;
                colors[0] = shader.color(pc);
                write_pixel(st, t, idx, z, true, &colors, count);
            }
        }
    }
}

pub(super) fn assert_same_target(actual: &RenderTarget, expected: &RenderTarget, label: &str) {
    assert_eq!(
        actual.primary_rgba8(),
        expected.primary_rgba8(),
        "{label}: color"
    );
    assert_eq!(actual.depth, expected.depth, "{label}: depth");
    assert_eq!(actual.stencil, expected.stencil, "{label}: stencil");
}

/// 4-quad point batching must stay bit-identical to the per-pixel loop for every size,
/// partial clip, circular discard, alpha blend, forced alpha, and depth test.
#[test]
pub(super) fn batched_points_match_per_pixel_reference() {
    let coord = program(
        VS_BASIC,
        r#"precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }"#,
    );
    let circle = program(
        VS_BASIC,
        r#"precision highp float;
void main() {
  vec2 p = gl_PointCoord - vec2(0.5, 0.5);
  if (length(p) > 0.5) discard;
  gl_FragColor = vec4(gl_PointCoord, 0.5, 1.0);
}"#,
    );
    let solid = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.5]));

    for size in [1.0f32, 2.0, 3.5, 7.0, 16.0, 33.0] {
        let mut p = vertex(0.0, 0.0, 0.0, 1.0);
        p.point_size = size;
        let st = state(32, 32);
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        draw(PrimitiveMode::Points, &[p], &coord, &st, &mut actual);
        reference_points(&[p], &st, &mut expected, PointShader::Coord);
        assert_same_target(&actual, &expected, &format!("coord size {size}"));
    }

    // Constant vertex varyings must be splatted into every lane of every quad.
    let vary_prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
    );
    let mut vp = varying(0.0, 0.0, 0.0, 1.0, &[0.25, 0.5, 0.75, 1.0]);
    vp.point_size = 6.0;
    let st = state(32, 32);
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    draw(PrimitiveMode::Points, &[vp], &vary_prog, &st, &mut actual);
    reference_points(
        &[vp],
        &st,
        &mut expected,
        PointShader::Const([0.25, 0.5, 0.75, 1.0]),
    );
    assert_same_target(&actual, &expected, "constant varyings");

    // Odd positions exercise partial edge quads; two points check the per-point flush.
    let mut a = vertex(-0.55, 0.35, 0.0, 1.0);
    a.point_size = 5.5;
    let mut b = vertex(0.4, -0.2, 0.0, 1.0);
    b.point_size = 2.0;
    let st = state(32, 32);
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    draw(PrimitiveMode::Points, &[a, b], &coord, &st, &mut actual);
    reference_points(&[a, b], &st, &mut expected, PointShader::Coord);
    assert_same_target(&actual, &expected, "odd positions");

    // Partial clip at the viewport corner.
    let mut clipped = vertex(-1.0, 1.0, 0.0, 1.0);
    clipped.point_size = 16.0;
    let st = state(32, 32);
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    draw(PrimitiveMode::Points, &[clipped], &coord, &st, &mut actual);
    reference_points(&[clipped], &st, &mut expected, PointShader::Coord);
    assert_same_target(&actual, &expected, "partial clip");

    // Circular discard leaves every corner pixel untouched.
    let mut disc = vertex(0.0, 0.0, 0.0, 1.0);
    disc.point_size = 16.0;
    let st = state(32, 32);
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    draw(PrimitiveMode::Points, &[disc], &circle, &st, &mut actual);
    reference_points(&[disc], &st, &mut expected, PointShader::CircleDiscard);
    assert_same_target(&actual, &expected, "circular discard");
    assert_eq!(pixel(&actual, 8, 8), [0, 0, 0, 0], "discarded corner");
    assert_ne!(pixel(&actual, 16, 16), [0, 0, 0, 0], "kept center");

    // Alpha blend over a cleared destination.
    let mut blend_point = vertex(0.0, 0.0, 0.0, 1.0);
    blend_point.point_size = 7.0;
    let mut st = state(32, 32);
    st.blend = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::SrcAlpha,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    actual.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    expected.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    draw(
        PrimitiveMode::Points,
        &[blend_point],
        &solid,
        &st,
        &mut actual,
    );
    reference_points(
        &[blend_point],
        &st,
        &mut expected,
        PointShader::Const([1.0, 0.0, 0.0, 0.5]),
    );
    assert_same_target(&actual, &expected, "alpha blend");

    // Forced opaque alpha with a depth test that both paths run identically.
    let mut forced = vertex(0.0, 0.0, -0.5, 1.0);
    forced.point_size = 9.0;
    let mut st = state(32, 32);
    st.force_opaque_alpha = true;
    st.depth.test_enabled = true;
    let forced_prog = program(VS_BASIC, &fs_const([0.0, 1.0, 0.0, 0.0]));
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    actual.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
    expected.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
    actual.clear_depth(0.5, true, None);
    expected.clear_depth(0.5, true, None);
    // The reference writes the plane directly, so it must not stay deferred.
    expected.materialize_depth();
    draw(
        PrimitiveMode::Points,
        &[forced],
        &forced_prog,
        &st,
        &mut actual,
    );
    reference_points(
        &[forced],
        &st,
        &mut expected,
        PointShader::Const([0.0, 1.0, 0.0, 0.0]),
    );
    assert_same_target(&actual, &expected, "forced alpha with depth");
}

/// The untiled linear-RGBA8 point flush (discarded alpha-blended sprites and opaque
/// sprites, partial edge quads, forced alpha) matches the generic per-pixel path.
#[test]
pub(super) fn rgba8_target_point_flush_matches_generic_path() {
    const FS_DISCARD: &str = r#"precision highp float;
varying vec4 v_color;
void main() {
    vec2 p = gl_PointCoord - vec2(0.5, 0.5);
    float r = length(p);
    if (r > 0.47) discard;
    float a = (1.0 - r * 2.0) * 0.85;
    gl_FragColor = vec4(v_color.rgb * (0.6 + 0.4 * (1.0 - r * 2.0)), a);
}"#;
    let disc_prog = program(VS_VARY, FS_DISCARD);
    let opaque_prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
    );
    let (w, h) = (37u32, 29u32);
    let mut verts = Vec::new();
    for (i, (x, y, size)) in [
        (-0.9f32, 0.85f32, 9.0f32),
        (0.0, 0.0, 13.5),
        (0.55, -0.35, 7.0),
        (-0.1, 0.4, 5.5),
        (0.95, -0.9, 11.0),
    ]
    .iter()
    .enumerate()
    {
        let c = [(i as f32 * 0.2).fract(), 0.45, 0.85, 0.4 + i as f32 * 0.1];
        let mut v = varying(*x, *y, 0.0, 1.0, &c);
        v.point_size = *size;
        verts.push(v);
    }
    let cases: [(&str, &CompiledProgram, Option<BlendState>, bool); 6] = [
        (
            "discard src-alpha",
            &disc_prog,
            Some(src_alpha_blend(false)),
            false,
        ),
        (
            "discard src-alpha force",
            &disc_prog,
            Some(src_alpha_blend(false)),
            true,
        ),
        ("discard premult", &disc_prog, Some(premult_blend()), false),
        ("discard add", &disc_prog, Some(one_one_blend()), false),
        ("opaque", &opaque_prog, None, false),
        ("opaque force", &opaque_prog, None, true),
    ];
    for (label, prog, blend, force) in cases {
        let mut st = state(w, h);
        if let Some(blend) = blend {
            st.blend = blend;
        }
        st.force_opaque_alpha = force;
        let setup = |t: &mut RenderTarget| {
            t.clear_color([0.2, 0.55, 0.9, 0.7], [true; 4], None);
        };
        let mut fast = target(w, h);
        setup(&mut fast);
        let mut generic = target(w, h);
        setup(&mut generic);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Points,
            &verts,
            prog,
            &[],
            &NullSampler,
            &st,
            &mut fast,
            &mut vm,
        );
        assert!(
            raster.rgba8_target_flushes > 0,
            "{label}: fast flush must run"
        );
        let mut raster = Rasterizer::new();
        let generic_st = generic_state(st);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Points,
            &verts,
            prog,
            &[],
            &NullSampler,
            &generic_st,
            &mut generic,
            &mut vm,
        );
        assert_eq!(
            raster.rgba8_target_flushes, 0,
            "{label}: generic path must not flush"
        );
        assert_identical(&fast, &generic);
    }
}

/// Many small points share one batch, while overlapping depth-tested sprites flush first
/// so their depth tests still see the earlier sprite's writes.
#[test]
pub(super) fn points_batch_across_sprites_and_flush_on_overlap() {
    let coord = program(
        VS_BASIC,
        r#"precision highp float;
void main() { gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }"#,
    );
    let mut sprites = Vec::new();
    for i in 0..12 {
        let x = -0.8 + (i % 4) as f32 * 0.4;
        let y = -0.6 + (i / 4) as f32 * 0.4;
        let mut p = vertex(x, y, 0.0, 1.0);
        p.point_size = 2.0;
        sprites.push(p);
    }
    let st = state(32, 32);
    let mut actual = target(32, 32);
    let mut expected = target(32, 32);
    draw(PrimitiveMode::Points, &sprites, &coord, &st, &mut actual);
    reference_points(&sprites, &st, &mut expected, PointShader::Coord);
    assert_same_target(&actual, &expected, "many small sprites");

    let mut near = vertex(-0.2, 0.1, -0.3, 1.0);
    near.point_size = 7.0;
    let mut far = vertex(-0.2, 0.1, 0.3, 1.0);
    far.point_size = 7.0;
    let mut st = state(32, 32);
    st.depth = depth_state();
    for order in [[near, far], [far, near]] {
        let mut actual = target(32, 32);
        let mut expected = target(32, 32);
        expected.materialize_depth();
        draw(PrimitiveMode::Points, &order, &coord, &st, &mut actual);
        reference_points(&order, &st, &mut expected, PointShader::Coord);
        assert_same_target(&actual, &expected, "overlapping depth-tested sprites");
    }
}

#[test]
pub(super) fn effective_color_outputs_clamps_to_attached_planes() {
    let mut t = target(4, 4);
    let mut st = state(4, 4);
    assert_eq!(effective_color_outputs(4, &st, &t), 1);
    t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(4, 4));
    assert_eq!(effective_color_outputs(4, &st, &t), 1);
    st.draw_buffers[1] = Some(1);
    assert_eq!(effective_color_outputs(4, &st, &t), 2);
    assert_eq!(effective_color_outputs(1, &st, &t), 1);
    st.draw_buffers[1] = Some(3);
    assert_eq!(effective_color_outputs(4, &st, &t), 1);
    st.draw_buffers[1] = Some(1);
    st.draw_buffers[0] = None;
    assert_eq!(effective_color_outputs(4, &st, &t), 2);
    assert_eq!(effective_color_outputs(0, &st, &t), 0);
}

/// A two-output shader must still write both attached planes through `flush_mrt`.
#[test]
pub(super) fn mrt_draw_writes_every_attached_plane() {
    const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 a;\nlayout(location = 1) out vec4 b;\n\
             void main() { a = vec4(1.0, 0.0, 0.0, 1.0); b = vec4(0.0, 1.0, 0.5, 1.0); }";
    let prog = program2(VS2, fs);
    let verts = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(1.0, 1.0, 0.0, 1.0),
    ];
    let mut t = target(8, 8);
    t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(8, 8));
    let mut st = state(8, 8);
    st.draw_buffers = [Some(0), Some(1), None, None];
    assert_eq!(effective_color_outputs(2, &st, &t), 2);
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255], "plane 0");
    let bytes = match t.colors[1].as_ref().expect("second plane") {
        crate::target::ColorPlane::Rgba8(v) => v.clone(),
        _ => panic!("expected an RGBA8 plane"),
    };
    let base = (6 * 8 + 6) * 4;
    assert_eq!(&bytes[base..base + 4], &[0, 255, 128, 255], "plane 1");

    // The same shader on a single-attachment target keeps output 1 discarded.
    let mut single = target(8, 8);
    let st = state(8, 8);
    assert_eq!(effective_color_outputs(2, &st, &single), 1);
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut single);
    assert_eq!(pixel(&single, 6, 6), [255, 0, 0, 255]);

    // A four-output shader is clamped the same way, so output 0 still lands.
    let fs4 = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 a;\nlayout(location = 1) out vec4 b;\n\
             layout(location = 2) out vec4 c;\nlayout(location = 3) out vec4 d;\n\
             void main() { a = vec4(1.0, 0.0, 0.0, 1.0);\n\
             b = vec4(0.0); c = vec4(0.0); d = vec4(0.0); }";
    let prog4 = program2(VS2, fs4);
    let mut four = target(8, 8);
    assert_eq!(effective_color_outputs(4, &st, &four), 1);
    draw(PrimitiveMode::Triangles, &verts, &prog4, &st, &mut four);
    assert_eq!(pixel(&four, 6, 6), [255, 0, 0, 255]);
}

/// Opaque depth-tested MRT draws on float planes use the target-depth early-Z walk and
/// the batched float flush: near pixels reject far ones, and partial quads write exactly
/// the covered lanes.
#[test]
pub(super) fn mrt_float_opaque_zless_and_batched_flush_match_depth() {
    const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let make_fs = |a: [f32; 4], b: [f32; 4], c: [f32; 4]| {
        format!(
            "#version 300 es\nprecision highp float;\n\
                 layout(location = 0) out vec4 a;\nlayout(location = 1) out vec4 b;\n\
                 layout(location = 2) out vec4 c;\n\
                 void main() {{ a = vec4({:?}, {:?}, {:?}, {:?}); \
                 b = vec4({:?}, {:?}, {:?}, {:?}); c = vec4({:?}, {:?}, {:?}, {:?}); }}",
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3]
        )
    };
    let near_prog = program2(
        VS2,
        &make_fs(
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.25, 0.5, 0.75, 1.0],
        ),
    );
    let far_prog = program2(
        VS2,
        &make_fs(
            [0.0, 0.0, 1.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ),
    );
    let part_prog = program2(
        VS2,
        &make_fs(
            [0.5, 0.5, 0.5, 1.0],
            [0.25, 0.25, 0.25, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ),
    );
    let mut t = target(16, 16);
    t.colors[0] = Some(ColorPlane::new_rgba32f(16, 16));
    t.colors[1] = Some(ColorPlane::new_rgba32f(16, 16));
    t.colors[2] = Some(ColorPlane::new_rgba32f(16, 16));
    let mut st = state(16, 16);
    st.depth = depth_state();
    st.draw_buffers = [Some(0), Some(1), Some(2), None];
    let mut near = fullscreen(-0.5);
    for v in &mut near {
        v.clip[2] = -0.5;
    }
    let far = fullscreen(0.0);
    draw(PrimitiveMode::Triangles, &near, &near_prog, &st, &mut t);
    let floats = |t: &RenderTarget, plane: usize| -> Vec<f32> {
        match t.colors[plane].as_ref().expect("plane") {
            ColorPlane::Rgba32F(v) => v.as_ref().clone(),
            _ => panic!("expected Rgba32F"),
        }
    };
    let check_px = |t: &RenderTarget, x: usize, y: usize, want: [[f32; 4]; 3]| {
        let base = (y * 16 + x) * 4;
        for (plane, expect) in want.iter().enumerate() {
            let v = floats(t, plane);
            assert_eq!(&v[base..base + 4], expect, "plane {plane} pixel ({x},{y})");
        }
    };
    let near_px = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.25, 0.5, 0.75, 1.0],
    ];
    check_px(&t, 8, 8, near_px);
    assert!((t.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.25).abs() < 1e-6);
    // The far draw is fully occluded by the near draw's stored depth.
    draw(PrimitiveMode::Triangles, &far, &far_prog, &st, &mut t);
    check_px(&t, 8, 8, near_px);
    assert!((t.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.25).abs() < 1e-6);
    // A clipped triangle writes its partial edge quads without touching the far side.
    let part = [
        vertex(-1.0, -1.0, -0.75, 1.0),
        vertex(0.0, -1.0, -0.75, 1.0),
        vertex(-1.0, 0.0, -0.75, 1.0),
    ];
    draw(PrimitiveMode::Triangles, &part, &part_prog, &st, &mut t);
    let part_px = [
        [0.5, 0.5, 0.5, 1.0],
        [0.25, 0.25, 0.25, 1.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    check_px(&t, 2, 12, part_px);
    check_px(&t, 12, 2, near_px);
}

/// Mixed linear `Rgba8` and `Rgba32F` MRT attachments take the batched opaque flush
/// and must match the per-pixel `write_pixel_att` reference, including partial edge
/// quads and depth-rejected draws on a non-multiple-of-two target.
#[test]
pub(super) fn mrt_mixed_rgba8_and_float_opaque_flush_matches_write_pixel_att() {
    const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 a;\nlayout(location = 1) out vec4 b;\n\
             layout(location = 2) out vec4 c;\n\
             void main() { a = vec4(0.8, 0.4, 0.2, 0.6); b = vec4(0.25, 0.5, 0.75, 1.0); \
             c = vec4(1.0, 0.0, 0.5, 1.0); }";
    let prog = program2(VS2, fs);
    let (w, h) = (17u32, 13u32);
    let make = || {
        let mut t = target(w, h);
        t.colors[0] = Some(ColorPlane::new_rgba8(w, h));
        t.colors[1] = Some(ColorPlane::new_rgba32f(w, h));
        t.colors[2] = Some(ColorPlane::new_rgba8(w, h));
        t
    };
    let mut st = state(w, h);
    st.depth = depth_state();
    st.draw_buffers = [Some(0), Some(1), Some(2), None];
    let render = |state: &DrawState| {
        let mut t = make();
        let mut near = fullscreen(-0.5);
        for v in &mut near {
            v.clip[2] = -0.5;
        }
        draw(PrimitiveMode::Triangles, &near, &prog, state, &mut t);
        // Fully rejected by the near draw's stored depth.
        let far = fullscreen(0.0);
        draw(PrimitiveMode::Triangles, &far, &prog, state, &mut t);
        // Partial triangle with edge quads and partial coverage masks.
        let part = [
            vertex(-1.0, -1.0, -0.75, 1.0),
            vertex(0.0, -1.0, -0.75, 1.0),
            vertex(-1.0, 0.0, -0.75, 1.0),
        ];
        draw(PrimitiveMode::Triangles, &part, &prog, state, &mut t);
        t
    };
    let fast = render(&st);
    let reference = render(&generic_state(st));
    assert_eq!(
        fast.primary_rgba8(),
        reference.primary_rgba8(),
        "attachment 0"
    );
    assert_eq!(fast.depth, reference.depth, "depth");
    assert_eq!(fast.stencil, reference.stencil, "stencil");
    for att in 0..MAX_MRT_OUTPUTS {
        match (fast.colors[att].as_ref(), reference.colors[att].as_ref()) {
            (None, None) => {}
            (Some(ColorPlane::Rgba8(a)), Some(ColorPlane::Rgba8(b))) => {
                assert_eq!(a.bytes, b.bytes, "rgba8 attachment {att}");
            }
            (Some(ColorPlane::Rgba32F(a)), Some(ColorPlane::Rgba32F(b))) => {
                assert_eq!(a.len(), b.len(), "float attachment {att} length");
                for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
                    assert_eq!(x.to_bits(), y.to_bits(), "float attachment {att} lane {i}");
                }
            }
            _ => panic!("attachment {att} format mismatch"),
        }
    }
    // The partial triangle overwrote the lower-left corner and the far draw changed nothing.
    let rgba = fast.primary_rgba8().expect("rgba8 attachment");
    let base = (12 * w as usize + 2) * 4;
    assert_eq!(&rgba[base..base + 4], &[204, 102, 51, 153]);
    let depth = fast.depth.as_ref().expect("depth attachment");
    assert!((depth[12 * w as usize + 2] - 0.125).abs() < 1e-6);
    assert!((depth[10 * w as usize + 10] - 0.25).abs() < 1e-6);
}

/// Fast opaque MRT (`Rgba8` + `Rgba32F` + depth) matches the generic per-pixel path
/// bit-exact, and blend, masked color, and stencil states stay on the generic path.
#[test]
pub(super) fn mrt_opaque_flush_matches_generic_and_bypasses_negative_controls() {
    const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 a;\nlayout(location = 1) out vec4 b;\n\
             void main() { a = vec4(0.8, 0.4, 0.2, 1.0); b = vec4(0.25, 0.5, 0.75, 1.0); }";
    let prog = program2(VS2, fs);
    let (w, h) = (9u32, 7u32);
    let make = || {
        let mut t = target(w, h);
        t.colors[0] = Some(ColorPlane::new_rgba8(w, h));
        t.colors[1] = Some(ColorPlane::new_rgba32f(w, h));
        t
    };
    let mut base = state(w, h);
    base.depth = depth_state();
    base.draw_buffers = [Some(0), Some(1), None, None];
    let render = |state: &DrawState| {
        let mut t = make();
        draw(
            PrimitiveMode::Triangles,
            &fullscreen(-0.25),
            &prog,
            state,
            &mut t,
        );
        t
    };
    let assert_same = |a: &RenderTarget, b: &RenderTarget, label: &str| {
        assert_eq!(
            a.primary_rgba8(),
            b.primary_rgba8(),
            "{label}: attachment 0"
        );
        assert_eq!(a.depth, b.depth, "{label}: depth");
        for att in 0..2 {
            match (a.colors[att].as_ref(), b.colors[att].as_ref()) {
                (Some(ColorPlane::Rgba8(x)), Some(ColorPlane::Rgba8(y))) => {
                    assert_eq!(x.bytes, y.bytes, "{label}: rgba8 attachment {att}");
                }
                (Some(ColorPlane::Rgba32F(x)), Some(ColorPlane::Rgba32F(y))) => {
                    assert_eq!(x.len(), y.len(), "{label}: float length {att}");
                    for (i, (u, v)) in x.iter().zip(y.iter()).enumerate() {
                        assert_eq!(u.to_bits(), v.to_bits(), "{label}: float {att} lane {i}");
                    }
                }
                _ => panic!("{label}: attachment {att} format mismatch"),
            }
        }
    };

    let fast = render(&base);
    let reference = render(&generic_state(base));
    assert_same(&fast, &reference, "opaque mrt");

    // Blend enabled: one-one onto a zero clear equals the source, but must not take the
    // opaque fast path; compare with the generic reference.
    let mut blend = base;
    blend.blend = BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::One,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::One,
        eq_rgb: BlendEquation::Add,
        eq_alpha: BlendEquation::Add,
        ..BlendState::default()
    };
    let blended = render(&blend);
    assert_same(&blended, &fast, "blend control");
    assert_same(&blended, &render(&generic_state(blend)), "blend reference");

    // Partial color mask: the masked green channel must stay clear on both planes.
    let mut masked = base;
    masked.color_mask = [true, false, true, true];
    let masked_out = render(&masked);
    let rgba = masked_out.primary_rgba8().expect("rgba8 plane");
    assert_eq!(rgba[0..4], [204, 0, 51, 255], "masked rgba8 pixel");
    let floats = match masked_out.colors[1].as_ref().expect("float plane") {
        ColorPlane::Rgba32F(v) => v,
        _ => panic!("expected Rgba32F"),
    };
    assert_eq!(&floats[0..4], &[0.25, 0.0, 0.75, 1.0], "masked float pixel");
    assert_same(
        &masked_out,
        &render(&generic_state(masked)),
        "mask reference",
    );

    // Stencil test `Never`: the draw must write neither color nor depth.
    let never = StencilFace {
        func: CompareFunc::Never,
        ..StencilFace::default()
    };
    let mut stencilled = base;
    stencilled.stencil = StencilState {
        enabled: true,
        front: never,
        back: never,
    };
    let stencil_out = render(&stencilled);
    assert_eq!(
        stencil_out.primary_rgba8().expect("rgba8"),
        &[0u8; 9 * 7 * 4]
    );
    assert!(stencil_out
        .depth
        .as_ref()
        .expect("depth")
        .iter()
        .all(|&z| z == 1.0));
}

/// MRT color outputs and `gl_FragDepth` share one batch without aliasing each other.
#[test]
pub(super) fn mrt_and_frag_depth_use_separate_output_slots() {
    const VS2: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
             layout(location = 0) out vec4 c0;\nlayout(location = 1) out vec4 c1;\n\
             void main() { c0 = vec4(1.0, 0.0, 0.0, 1.0); c1 = vec4(0.0, 1.0, 0.0, 1.0);\n\
             gl_FragDepth = 0.25; }";
    let prog = program2(VS2, fs);
    assert!(prog.fs.reflection.writes_frag_depth);
    assert_eq!(prog.fs.reflection.color_output_count, 2);
    let verts = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(1.0, 1.0, 0.0, 1.0),
    ];
    let mut t = target(8, 8);
    t.colors[1] = Some(crate::target::ColorPlane::new_rgba8(8, 8));
    let mut st = state(8, 8);
    st.depth = depth_state();
    st.draw_buffers = [Some(0), Some(1), None, None];
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(
        pixel(&t, 6, 6),
        [255, 0, 0, 255],
        "color output 0 stays red"
    );
    let bytes = match t.colors[1].as_ref().expect("second plane") {
        crate::target::ColorPlane::Rgba8(v) => v.clone(),
        _ => panic!("expected an RGBA8 plane"),
    };
    let base = (6 * 8 + 6) * 4;
    assert_eq!(
        &bytes[base..base + 4],
        &[0, 255, 0, 255],
        "output 1 is not depth"
    );
    let depth = t.depth.as_ref().expect("depth buffer");
    assert!(
        (depth[6 * 8 + 6] - 0.25).abs() < 1e-6,
        "wrote {}",
        depth[6 * 8 + 6]
    );
}

#[test]
pub(super) fn lines_rasterize_a_single_pixel_row() {
    let prog = red();
    let st = state(8, 8);
    let mut t = target(8, 8);
    let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
    draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
    for x in 0..8usize {
        assert_eq!(pixel(&t, x, 4), [255, 0, 0, 255], "line pixel {x}");
    }
    for x in 0..8usize {
        assert_eq!(pixel(&t, x, 3), [0, 0, 0, 0]);
        assert_eq!(pixel(&t, x, 5), [0, 0, 0, 0]);
    }
}

#[test]
pub(super) fn viewport_and_scissor_clip_the_draw() {
    let prog = red();
    let mut st = state(8, 8);
    st.viewport = Rect {
        x: 2,
        y: 2,
        w: 4,
        h: 4,
    };
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 1, 3), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 6, 3), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 3, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 3, 6), [0, 0, 0, 0]);

    st.scissor = Some(Rect {
        x: 3,
        y: 3,
        w: 2,
        h: 2,
    });
    let mut t = target(8, 8);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 2, 2), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 5, 3), [0, 0, 0, 0]);
}

#[test]
pub(super) fn trivial_varying_fast_path_matches_the_vm() {
    let fs = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
    let mut prog = program(VS_VARY, fs);
    // Force path B: the emptied bytecode would render black through the VM.
    prog.fs.reflection.trivial = Some(TrivialFragment::VaryingColor { varying_slot: 0 });
    prog.fs.ops.clear();
    let st = state(8, 8);
    let mut t = target(8, 8);
    let verts = [
        varying(-1.0, 1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, 1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    // Barycentrics at (7.5, 0.5): 0.0625 / 0.875 / 0.0625 for red, red, blue.
    assert_eq!(pixel(&t, 7, 0), [239, 0, 16, 255]);
    assert_eq!(pixel(&t, 0, 7), [0, 0, 0, 0]);

    let mut constant = red();
    let red_bits = [
        1.0f32.to_bits(),
        0.0f32.to_bits(),
        0.0f32.to_bits(),
        1.0f32.to_bits(),
    ];
    constant.fs.reflection.trivial = Some(TrivialFragment::ConstantColor(red_bits));
    constant.fs.ops.clear();
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &verts, &constant, &st, &mut t);
    assert_eq!(pixel(&t, 7, 0), [255, 0, 0, 255]);
}

const VS_FLAT_BITS: &str = r#"#version 300 es
precision highp float;
precision highp int;
in vec2 a_pos;
in vec4 a_flat;
flat out vec4 vFlat;
void main() { vFlat = a_flat; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

const FS_FLAT_BITS: &str = r#"#version 300 es
precision highp float;
flat in vec4 vFlat;
out vec4 fragColor;
void main() { fragColor = vFlat; }
"#;

fn flat_bits_vertex(x: f32, y: f32, z: f32, w: f32, bits: [u32; 4]) -> ClipVertex {
    let mut varyings = [0.0; MAX_VARYING_SLOTS];
    for (dst, b) in varyings.iter_mut().zip(bits) {
        *dst = f32::from_bits(b);
    }
    ClipVertex {
        clip: [x, y, z, w],
        point_size: 1.0,
        varyings,
    }
}

fn render_flat_bits(
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    vrs: bool,
    untiled: bool,
    depth: bool,
) -> (RenderTarget, Rasterizer) {
    let prog = compile_and_link(VS_FLAT_BITS, FS_FLAT_BITS, GlApi::WebGl2, &[])
        .expect("flat bits program links");
    assert_eq!(prog.flat_varying_mask & 0xF, 0xF);
    let mut t = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], depth, false)
        .expect("rgba32f target");
    let mut st = state(w, h);
    if depth {
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Lequal,
            ..DepthState::default()
        };
        t.clear_depth(1.0, true, None);
    }
    let mut r = Rasterizer::new();
    r.set_vrs_2x2(vrs);
    r.set_force_vm(true);
    r.set_force_untiled(untiled);
    r.set_front_to_back_sort(false);
    let mut vm = ShaderVm::new();
    r.draw_primitives(
        PrimitiveMode::Triangles,
        verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    (t, r)
}

fn rgba32f_bits(t: &RenderTarget, w: u32, x: usize, y: usize) -> [u32; 4] {
    let ColorPlane::Rgba32F(plane) = t.colors[0].as_ref().expect("plane") else {
        panic!("expected Rgba32F target");
    };
    let idx = (y * w as usize + x) * 4;
    [
        plane[idx].to_bits(),
        plane[idx + 1].to_bits(),
        plane[idx + 2].to_bits(),
        plane[idx + 3].to_bits(),
    ]
}

/// Flat varyings must deliver every 32-bit pattern unchanged, including NaN-like integers,
/// `-0.0`, and signaling-NaN bits, across tiled, untiled, VRS, depth, rect, and clip paths.
#[test]
pub(super) fn flat_varying_transport_preserves_exact_bits() {
    let bits = [0x7fff_ffffu32, 0x8000_0000, 0xffff_ffff, 0x7f80_0001];
    let (w, h) = (64u32, 64u32);
    // Fullscreen triangle; the third vertex is the provoking vertex.
    let tri = [
        flat_bits_vertex(-1.0, -1.0, 0.0, 1.0, [0, 0, 0, 0]),
        flat_bits_vertex(3.0, -1.0, 0.0, 1.0, [0, 0, 0, 0]),
        flat_bits_vertex(-1.0, 3.0, 0.0, 1.0, bits),
    ];
    for (vrs, untiled, depth) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (false, false, true),
    ] {
        let (t, _) = render_flat_bits(&tri, w, h, vrs, untiled, depth);
        for y in 0..h as usize {
            for x in 0..w as usize {
                assert_eq!(
                    rgba32f_bits(&t, w, x, y),
                    bits,
                    "vrs={vrs} untiled={untiled} depth={depth} pixel ({x},{y})"
                );
            }
        }
    }

    // Two triangles collapsing to one rect must keep NaN-like flat bits equal via bits.
    let quad = [
        flat_bits_vertex(-1.0, -1.0, 0.0, 1.0, bits),
        flat_bits_vertex(1.0, -1.0, 0.0, 1.0, bits),
        flat_bits_vertex(1.0, 1.0, 0.0, 1.0, bits),
        flat_bits_vertex(-1.0, -1.0, 0.0, 1.0, bits),
        flat_bits_vertex(1.0, 1.0, 0.0, 1.0, bits),
        flat_bits_vertex(-1.0, 1.0, 0.0, 1.0, bits),
    ];
    for (vrs, untiled) in [(false, false), (true, false), (false, true)] {
        let (t, raster) = render_flat_bits(&quad, w, h, vrs, untiled, false);
        if !vrs {
            assert_eq!(raster.tris.len(), 1, "rect pair must collapse");
        }
        for y in 0..h as usize {
            for x in 0..w as usize {
                assert_eq!(
                    rgba32f_bits(&t, w, x, y),
                    bits,
                    "rect vrs={vrs} untiled={untiled} pixel ({x},{y})"
                );
            }
        }
    }

    // A near-clipped triangle takes `emit_clipped_triangle` and `push`; the located pixel
    // is inside the clipped polygon.
    let clipped = [
        flat_bits_vertex(-1.0, -1.0, 0.0, 1.0, [0, 0, 0, 0]),
        flat_bits_vertex(1.0, -1.0, 0.0, 1.0, [0, 0, 0, 0]),
        flat_bits_vertex(0.0, 2.0, -3.0, 1.0, bits),
    ];
    for untiled in [false, true] {
        let (t, _) = render_flat_bits(&clipped, w, h, false, untiled, false);
        assert_eq!(
            rgba32f_bits(&t, w, 32, 48),
            bits,
            "clipped untiled={untiled}"
        );
    }
}
