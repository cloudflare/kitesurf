// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// `LEQUAL` is the Three.js and MapLibre default: it must take the early-Z fast path
/// and overwrite equal depth, while `LESS` still rejects it.
#[test]
pub(super) fn lequal_takes_the_early_z_fast_path_and_overwrites_equal_depth() {
    let prog = untested_program();
    let r = &prog.fs.reflection;
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let mut st = state(16, 16);
    st.depth = depth_state();
    assert!(
        opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true),
        "LESS fast path"
    );

    let render = |st: &DrawState| {
        let mut t = target(16, 16);
        draw(
            PrimitiveMode::Triangles,
            &colored_quad(red),
            &prog,
            st,
            &mut t,
        );
        draw(
            PrimitiveMode::Triangles,
            &colored_quad(blue),
            &prog,
            st,
            &mut t,
        );
        t
    };
    let less = render(&st);
    let less_reference = render(&generic_state(st));
    assert_identical(&less, &less_reference);
    assert_eq!(
        pixel(&less, 8, 8),
        [255, 0, 0, 255],
        "LESS must keep the first color"
    );
    assert!((less.depth.as_ref().expect("depth")[8 * 16 + 8] - 0.5).abs() < 1e-6);

    st.depth.func = CompareFunc::Lequal;
    assert!(
        opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true),
        "LEQUAL fast path"
    );
    let lequal = render(&st);
    let lequal_reference = render(&generic_state(st));
    assert_identical(&lequal, &lequal_reference);
    assert_eq!(
        pixel(&lequal, 8, 8),
        [0, 0, 255, 255],
        "LEQUAL must overwrite equal depth"
    );

    // Negative control: funcs outside the fast path stay on the generic loop and
    // still reject equal depth (NOTEQUAL must keep the first color).
    st.depth.func = CompareFunc::Notequal;
    assert!(!opaque_draw(&st, true, 1, r.uses_discard, r.trivial, true));
    let notequal = render(&st);
    assert_eq!(
        pixel(&notequal, 8, 8),
        [255, 0, 0, 255],
        "NOTEQUAL must reject equal depth"
    );
    let notequal_reference = render(&generic_state(st));
    assert_identical(&notequal, &notequal_reference);
}

/// A near-plane clip replaces an endpoint's position, so its varyings must be
/// interpolated at the clipped endpoint rather than carried from the original one.
#[test]
pub(super) fn near_clipped_line_interpolates_clipped_endpoint_varyings() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_zw;
attribute float a_p;
varying float v_p;
void main() { v_p = a_p; gl_Position = vec4(a_pos, a_zw.x, a_zw.y); }
"#;
    const FS: &str = r#"
precision highp float;
varying float v_p;
void main() { gl_FragColor = vec4(v_p, 0.0, 0.0, 1.0); }
"#;
    let prog = program(VS, FS);
    assert_eq!(prog.total_varying_slots, 1);
    let st = state(8, 8);
    // `a` sits behind the near plane, so clipping puts its varying at 2/3 and its
    // position at x = 5.33; using the raw endpoint would start the ramp at 0.
    let a = varying(-1.0, 0.0, -3.0, 1.0, &[0.0]);
    let b = varying(1.0, 0.0, 0.0, 1.0, &[1.0]);
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &[a, b], &prog, &st, &mut t);
    assert_eq!(
        pixel(&t, 4, 4),
        [0, 0, 0, 0],
        "clipped-away pixel must stay clear"
    );
    let start = pixel(&t, 5, 4)[0] as i32;
    let end = pixel(&t, 7, 4)[0] as i32;
    assert!(
        (start - 170).abs() <= 2,
        "clipped start red = {start}, want 170"
    );
    assert!((end - 227).abs() <= 2, "clipped end red = {end}, want 227");

    // Negative control: an unclipped line keeps interpolating end to end.
    let mut t = target(8, 8);
    let plain = [varying(-1.0, 0.0, 0.0, 1.0, &[0.0]), b];
    draw(PrimitiveMode::Lines, &plain, &prog, &st, &mut t);
    let mid = pixel(&t, 5, 4)[0] as i32;
    assert!((mid - 159).abs() <= 2, "unclipped red = {mid}, want 159");
    assert_eq!(pixel(&t, 0, 4), [0, 0, 0, 255]);
}

/// Geometry past `z = w` is cut at the far plane; without the clip the top half of
/// this triangle would draw with its depth flattened to 1.0.
#[test]
pub(super) fn far_plane_clips_triangles_instead_of_flattening_them() {
    let prog = red();
    let st = state(16, 16);
    let drawn = [255, 0, 0, 255];
    let clear = [0, 0, 0, 0];
    let crossing = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(0.0, 1.0, 2.0, 1.0),
    ];
    let mut t = target(16, 16);
    draw(PrimitiveMode::Triangles, &crossing, &prog, &st, &mut t);
    assert_clean(&t, drawn, clear);
    assert_eq!(pixel(&t, 8, 8), drawn, "in-front half must draw");
    assert_eq!(pixel(&t, 8, 12), drawn);
    assert_eq!(pixel(&t, 0, 15), drawn);
    assert_eq!(pixel(&t, 8, 7), clear, "pixel past the far plane");
    assert_eq!(pixel(&t, 8, 4), clear, "pixel past the far plane");

    // A triangle entirely beyond the far plane covers no pixel at all.
    let beyond = [
        vertex(-1.0, -1.0, 2.0, 1.0),
        vertex(1.0, -1.0, 2.0, 1.0),
        vertex(0.0, 1.0, 2.0, 1.0),
    ];
    let mut t = target(16, 16);
    draw(PrimitiveMode::Triangles, &beyond, &prog, &st, &mut t);
    assert_clean(&t, drawn, clear);
    for y in 0..16usize {
        for x in 0..16usize {
            assert_eq!(
                pixel(&t, x, y),
                clear,
                "pixel ({x}, {y}) beyond the far plane"
            );
        }
    }

    // Negative control: an in-frustum triangle keeps every pixel it covers.
    let inside = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(0.0, 1.0, 0.0, 1.0),
    ];
    let mut t = target(16, 16);
    draw(PrimitiveMode::Triangles, &inside, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 8, 4), drawn);
    assert_eq!(pixel(&t, 8, 15), drawn);
}

/// A line endpoint past `z = w` is cut at the far plane, so the segment stops where
/// its depth reaches 1.0 instead of covering the whole row.
#[test]
pub(super) fn far_plane_clips_lines() {
    let prog = red();
    let st = state(8, 8);
    let drawn = [255, 0, 0, 255];
    let clear = [0, 0, 0, 0];
    // The far plane meets this line at clip x = 0, i.e. screen x = 4.
    let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 2.0, 1.0)];
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
    for x in 0..=4usize {
        assert_eq!(pixel(&t, x, 4), drawn, "in-front line pixel {x}");
    }
    for x in 5..8usize {
        assert_eq!(pixel(&t, x, 4), clear, "line past the far plane at {x}");
    }

    // Negative control: the same line in front of the far plane spans the target.
    let mut t = target(8, 8);
    let flat = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
    draw(PrimitiveMode::Lines, &flat, &prog, &st, &mut t);
    for x in 0..8usize {
        assert_eq!(pixel(&t, x, 4), drawn, "unclipped line pixel {x}");
    }
}

/// `lineWidth = 2` is two pixels wide, not three: the old `round((w - 1) / 2)` span
/// covered the sample row plus one pixel on each side.
#[test]
pub(super) fn line_width_two_draws_exactly_two_pixels() {
    let prog = red();
    let mut st = state(8, 8);
    let verts = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
    let drawn = [255, 0, 0, 255];
    let clear = [0, 0, 0, 0];

    st.line_width = 2.0;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
    for x in 0..8usize {
        assert_eq!(pixel(&t, x, 4), drawn, "row 4 at {x}");
        assert_eq!(pixel(&t, x, 5), drawn, "row 5 at {x}");
        assert_eq!(pixel(&t, x, 3), clear, "row 3 at {x}");
        assert_eq!(pixel(&t, x, 6), clear, "row 6 at {x}");
    }

    // Negative controls: width 1 stays one pixel and width 3 stays three.
    st.line_width = 1.0;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
    for x in 0..8usize {
        assert_eq!(pixel(&t, x, 4), drawn, "width 1 row 4 at {x}");
    }
    assert_eq!(pixel(&t, 4, 3), clear);
    assert_eq!(pixel(&t, 4, 5), clear);

    st.line_width = 3.0;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &verts, &prog, &st, &mut t);
    for x in 0..8usize {
        for y in 3..=5usize {
            assert_eq!(pixel(&t, x, y), drawn, "width 3 pixel ({x}, {y})");
        }
    }
    assert_eq!(pixel(&t, 4, 2), clear);
    assert_eq!(pixel(&t, 4, 6), clear);
}

/// The 16-lane line batch must match the per-pixel `shade_one` path byte for byte:
/// widths 1/2/4, near clipping, depth, blend, forced alpha, discard and builtins.
#[test]
pub(super) fn batched_lines_match_per_pixel_reference() {
    let (w, h) = (32u32, 16u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let prog = alpha_program(false);
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let line =
        |x0: i32, y0: i32, x1: i32, y1: i32, c0: [f32; 4], c1: [f32; 4], z0: f32, z1: f32| {
            [
                varying(clip_x(x0, w), clip_y(y0, h), z0, 1.0, &c0),
                varying(clip_x(x1, w), clip_y(y1, h), z1, 1.0, &c1),
            ]
        };
    let check = |name: &str, prog: &CompiledProgram, st: &DrawState, verts: &[ClipVertex]| {
        let batched = render_lines(prog, st, verts, w, h, clear, true);
        let reference = render_lines(prog, st, verts, w, h, clear, false);
        assert_identical(&batched, &reference);
        assert!(
            batched.primary_rgba8().is_some(),
            "{name}: missing color plane"
        );
    };

    let horizontal = line(0, 4, 32, 4, red, blue, 0.0, 0.0);
    for width in [1.0, 2.0, 4.0] {
        let mut st = state(w, h);
        st.line_width = width;
        check("horizontal", &prog, &st, &horizontal);
    }
    // Width 4 spans four rows: `lo = -1`, `hi = 2` around the sample row.
    let mut st = state(w, h);
    st.line_width = 4.0;
    let solid = line(0, 4, 32, 4, red, red, 0.0, 0.0);
    let wide = render_lines(&prog, &st, &solid, w, h, clear, true);
    for x in 0..w as usize {
        for y in 3..=6usize {
            assert_eq!(pixel(&wide, x, y), [255, 0, 0, 255], "width 4 ({x}, {y})");
        }
        assert_eq!(
            pixel(&wide, x, 2),
            [13, 38, 64, 255],
            "width 4 row 2 at {x}"
        );
        assert_eq!(
            pixel(&wide, x, 7),
            [13, 38, 64, 255],
            "width 4 row 7 at {x}"
        );
    }

    check(
        "vertical",
        &prog,
        &st,
        &line(8, 0, 8, 16, red, blue, 0.0, 0.0),
    );
    check(
        "diagonal",
        &prog,
        &st,
        &line(2, 1, 30, 15, red, blue, 0.0, 0.0),
    );
    // The first endpoint is behind the near plane, so clipping rewrites its position.
    check(
        "near-clipped",
        &prog,
        &st,
        &line(0, 4, 32, 4, red, blue, -3.0, 0.0),
    );

    let mut depth = state(w, h);
    depth.depth = depth_state();
    let overlap = [
        varying(clip_x(0, w), clip_y(4, h), -0.5, 1.0, &red),
        varying(clip_x(32, w), clip_y(4, h), -0.5, 1.0, &red),
        varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &blue),
        varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &blue),
    ];
    check("depth", &prog, &depth, &overlap);

    let mut blend = state(w, h);
    blend.blend = src_alpha_blend(false);
    check("blend", &prog, &blend, &horizontal);
    blend.force_opaque_alpha = true;
    check("force-alpha", &prog, &blend, &horizontal);

    let mut scissor = state(w, h);
    scissor.scissor = Some(Rect {
        x: 3,
        y: 2,
        w: 20,
        h: 6,
    });
    check("scissor", &prog, &scissor, &horizontal);

    let mut stencil = state(w, h);
    let face = StencilFace {
        func: CompareFunc::Always,
        ref_val: 5,
        zpass: StencilOp::Replace,
        ..StencilFace::default()
    };
    stencil.stencil = StencilState {
        enabled: true,
        front: face,
        back: face,
    };
    check("stencil", &prog, &stencil, &horizontal);

    // A varying alpha below 0.25 discards half of the line.
    let discard = alpha_program(true);
    let fade = [
        varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 0.0]),
        varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
    ];
    check("discard", &discard, &state(w, h), &fade);

    // `gl_FragCoord` and `gl_FragCoord.w` are per-lane in the batch.
    const FS_COORD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    gl_FragColor = vec4(gl_FragCoord.x / 32.0, gl_FragCoord.y / 16.0,
                        gl_FragCoord.w, gl_FragCoord.z);
}
"#;
    let coord = program(VS_VARY, FS_COORD);
    let mut coord_st = state(w, h);
    coord_st.depth = depth_state();
    check(
        "frag-coord",
        &coord,
        &coord_st,
        &line(0, 4, 32, 4, red, blue, -0.5, 0.5),
    );
}

/// `compact_for_program` empties `fs.ops`, so the line guard must read the reflection
/// flag: sampling/derivative shaders stay per-pixel, a pure-ALU shader keeps batching.
#[test]
pub(super) fn compacted_line_shaders_keep_quad_neighbour_guards() {
    const VS_UV: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec2 a_uv;
out vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    // A tinted sample is not the `Sampled2D` trivial pattern, so batching may engage.
    const FS_SAMPLE: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = texture(u_tex, v_uv) * vec4(0.5, 0.5, 0.5, 1.0); }
"#;
    // `dFdx`/`dFdy` read the other lanes of the 2x2 quad.
    const FS_DERIV: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;
void main() {
    vec2 dx = dFdx(v_uv);
    vec2 dy = dFdy(v_uv);
    fragColor = vec4(dx.x, dy.y, 0.0, 1.0);
}
"#;

    struct LineProbe {
        calls: core::cell::Cell<u32>,
        mixed: core::cell::Cell<u32>,
    }
    impl TextureSampler for LineProbe {
        fn sample_2d(&self, _s: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            [u, v, Lane4::zero(), Lane4::splat_f32(1.0)]
        }
        fn sample_2d_16(
            &self,
            _s: u8,
            u: &Lane16,
            v: &Lane16,
            _active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.calls.set(self.calls.get() + 1);
            // The per-pixel path splats one varying into every lane, so a mixed
            // quad would prove the batched 2x2 path (and a wrong implicit LOD).
            let u_lanes = u.to_array();
            if u_lanes.iter().any(|x| x.to_bits() != u_lanes[0].to_bits()) {
                self.mixed.set(self.mixed.get() + 1);
            }
            out[0] = *u;
            out[1] = *v;
            out[2] = Lane16::zero();
            out[3] = Lane16::splat_f32(1.0);
        }
        fn sample_2d_lod(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }
        fn sample_cube(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }
        fn texel_fetch_2d(&self, _: u8, _: Lane4, _: Lane4, _: Lane4) -> [Lane4; 4] {
            [Lane4::zero(); 4]
        }
        fn texture_size_2d(&self, _: u8, _: i32) -> (f32, f32) {
            (1.0, 1.0)
        }
    }

    let (w, h) = (32u32, 16u32);
    let verts = [
        varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[0.0, 0.5]),
        varying(clip_x(32, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.5]),
    ];
    let render = |prog: &CompiledProgram, sampler: &dyn TextureSampler| {
        let mut t = target(w, h);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Lines,
            &verts,
            prog,
            &[],
            sampler,
            &state(w, h),
            &mut t,
            &mut vm,
        );
        (t, raster.batch.last_line_batched)
    };

    // Textured shader: compaction empties `ops`, but the reflection flag still fires.
    let mut sampled = program2(VS_UV, FS_SAMPLE);
    sampled.fs.compact_for_program();
    assert!(
        sampled.fs.ops.is_empty(),
        "link lowering must empty the wide stream"
    );
    assert!(
        sampled.fs.reflection.needs_quad_neighbours,
        "sampling needs quad neighbours"
    );
    assert!(
        !sampled.fs.uses_explicit_derivatives(),
        "a compacted sampler has no derivative op"
    );
    let probe = LineProbe {
        calls: 0.into(),
        mixed: 0.into(),
    };
    let (sampled_t, sampled_batched) = render(&sampled, &probe);
    assert!(
        !sampled_batched,
        "textured lines must not use the 16-lane batch"
    );
    assert!(
        probe.calls.get() > 0,
        "textured lines must sample per pixel"
    );
    assert_eq!(
        probe.mixed.get(),
        0,
        "per-pixel lines must splat one UV into all lanes"
    );
    assert_eq!(pixel(&sampled_t, 0, 4)[3], 255, "the line must be shaded");

    // Derivative shader: the per-pixel path splats one varying into all lanes, so
    // both derivatives are exactly zero; the batched path would differ.
    let mut deriv = program2(VS_UV, FS_DERIV);
    deriv.fs.compact_for_program();
    assert!(
        deriv.fs.reflection.needs_quad_neighbours,
        "dFdx reads neighbouring lanes"
    );
    assert!(
        deriv.fs.uses_explicit_derivatives(),
        "RareMath keeps the wide stream, so the derivative flag survives compaction"
    );
    let (deriv_t, deriv_batched) = render(&deriv, &NullSampler);
    assert!(
        !deriv_batched,
        "derivative lines must not use the 16-lane batch"
    );
    for x in 0..w as usize {
        assert_eq!(
            pixel(&deriv_t, x, 4),
            [0, 0, 0, 255],
            "dFdx/dFdy must be zero at {x}"
        );
    }

    // Negative control: a compacted pure-ALU shader still takes the 16-lane batch.
    let mut alu = alpha_program(false);
    alu.fs.compact_for_program();
    assert!(alu.fs.fast_ops.is_some(), "pure ALU must lower");
    assert!(
        !alu.fs.reflection.needs_quad_neighbours,
        "pure ALU reads no quad neighbours"
    );
    let (_, alu_batched) = render(&alu, &NullSampler);
    assert!(alu_batched, "pure-ALU lines must keep the 16-lane batch");
}

/// GLSL measures `dFdy` down the window, so both `gl_FragCoord` derivatives are `+1.0`.
/// A `-1.0` here inverts `cross(dFdx(v), dFdy(v))` and every flat-shaded normal.
#[test]
pub(super) fn gl_frag_coord_derivatives_point_down_the_window() {
    const VS_POS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_DERIV: &str = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(dFdx(gl_FragCoord.x), dFdy(gl_FragCoord.y), 0.0, 1.0); }
"#;
    let (w, h) = (8u32, 8u32);
    let prog = program2(VS_POS, FS_DERIV);
    let verts = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(3.0, -1.0, 0.0, 1.0),
        vertex(-1.0, 3.0, 0.0, 1.0),
    ];
    let mut t = target(w, h);
    draw(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &state(w, h),
        &mut t,
    );
    for y in 0..h as usize {
        for x in 0..w as usize {
            assert_eq!(
                pixel(&t, x, y),
                [255, 255, 0, 255],
                "derivative sign at ({x}, {y})"
            );
        }
    }
}

/// A two-output line shader must reach `flush_mrt` with every attached plane intact.
#[test]
pub(super) fn batched_lines_write_every_mrt_plane() {
    const VS2: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec4 a_color;
out vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS2: &str = r#"#version 300 es
precision highp float;
in vec4 v_color;
layout(location = 0) out vec4 a;
layout(location = 1) out vec4 b;
void main() { a = v_color; b = vec4(1.0 - v_color.r, 0.5, v_color.b, 1.0); }
"#;
    let (w, h) = (16u32, 16u32);
    let prog = program2(VS2, FS2);
    let st = DrawState {
        draw_buffers: [Some(0), Some(1), None, None],
        ..state(w, h)
    };
    let verts = [
        varying(clip_x(0, w), clip_y(4, h), 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(clip_x(16, w), clip_y(4, h), 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let render = |batched: bool| {
        let mut t = target(w, h);
        t.colors[1] = Some(ColorPlane::new_rgba8(w, h));
        let mut raster = Rasterizer::new();
        raster.set_line_batching(batched);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Lines,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        t
    };
    let fast = render(true);
    let reference = render(false);
    assert_identical(&fast, &reference);
    let plane = |t: &RenderTarget| match t.colors[1].as_ref().expect("second plane") {
        ColorPlane::Rgba8(v) => v.clone(),
        _ => panic!("expected an RGBA8 plane"),
    };
    assert_eq!(plane(&fast), plane(&reference));
    assert!(
        plane(&fast).iter().any(|b| *b != 0),
        "second plane stayed empty"
    );
}

/// A near-eye `w` makes the screen deltas huge, so the f32 area products overflow and
/// `inf - inf` is NaN; the triangle must still rasterize and cover the viewport.
#[test]
pub(super) fn near_eye_triangle_survives_f32_area_overflow() {
    let prog = red();
    let st = state(16, 16);
    let drawn = [255, 0, 0, 255];
    // The near-eye vertex lands near (1e20, -1e20) px; the other two land at
    // (-1e5, 1e5) and (1e5, 1e5) px, so the whole target is inside the triangle.
    let a = vertex(1.25e14, 1.25e14, 0.0, 1e-5);
    let b = vertex(-12501.0, -12499.0, 0.0, 1.0);
    let c = vertex(12499.0, -12499.0, 0.0, 1.0);
    let project = |v: &ClipVertex| project_clip(v.clip, &st, 16.0).expect("projects").0;
    let (pa, pb, pc) = (project(&a), project(&b), project(&c));
    let area32 = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
    assert!(
        !area32.is_finite(),
        "the f32 area must overflow for this case: {area32}"
    );

    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut t = target(16, 16);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &[a, b, c],
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(raster.tris.len(), 1, "near-eye triangle was dropped");
    assert_eq!(
        raster.tris[0].min,
        [0, 0],
        "prepared triangle must span the viewport"
    );
    assert_eq!(raster.tris[0].max, [16, 16]);
    assert!(raster.tris[0].inv_area.is_finite() && raster.tris[0].inv_area > 0.0);
    for y in 0..16usize {
        for x in 0..16usize {
            assert_eq!(
                pixel(&t, x, y),
                drawn,
                "near-eye triangle missed ({x}, {y})"
            );
        }
    }

    // Negative control: a non-finite vertex is still rejected rather than binned.
    let inf = [vertex(f32::INFINITY, 0.0, 0.0, 1.0), b, c];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut t = target(16, 16);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &inf,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(raster.tris.is_empty(), "infinite vertex must not be binned");
}

/// An over-budget triangle batch is rejected before bins are allocated or pixels painted.
#[test]
pub(super) fn scratch_budget_rejects_oversized_batch() {
    let prog = red();
    let budget = 1024 * 1024;
    let tri = [
        vertex(-1.0, -1.0, 0.0, 1.0),
        vertex(1.0, -1.0, 0.0, 1.0),
        vertex(1.0, 1.0, 0.0, 1.0),
    ];
    let verts: Vec<ClipVertex> = (0..10_000).flat_map(|_| tri).collect();
    let mut raster = Rasterizer::new();
    raster.set_max_scratch_bytes(budget);
    let mut vm = ShaderVm::new();
    let mut t = target(1024, 1024);
    let st = state(1024, 1024);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(raster.last_draw_oom(), "over-budget draw must report OOM");
    assert_eq!(
        pixel(&t, 512, 512),
        [0, 0, 0, 0],
        "rejected draw writes no pixels"
    );
    let allocated = raster.tris.capacity() * core::mem::size_of::<PreparedTri>()
        + raster.vary.capacity() * core::mem::size_of::<f32>()
        + raster.tri_tiles.capacity() * core::mem::size_of::<[i32; 4]>()
        + raster.bin_counts.capacity() * core::mem::size_of::<u32>()
        + raster.bin_tris.capacity() * core::mem::size_of::<u32>()
        + raster.sort_a.capacity() * core::mem::size_of::<u64>()
        + raster.sort_b.capacity() * core::mem::size_of::<u64>();
    assert!(
        allocated <= budget,
        "scratch allocated {allocated} B over {budget} B"
    );

    // Negative control: a small triangle under the same cap draws and reports no OOM.
    let mut raster = Rasterizer::new();
    raster.set_max_scratch_bytes(budget);
    let mut vm = ShaderVm::new();
    let mut t = target(8, 8);
    let st = state(8, 8);
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &tri,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(!raster.last_draw_oom(), "small draw must fit the cap");
    assert_eq!(pixel(&t, 6, 6), [255, 0, 0, 255]);
}

/// A huge point or line draw must stop at `MAX_POINT_LINE_QUADS_PER_DRAW` instead of
/// shading every vertex, and report the truncation without panicking.
#[test]
pub(super) fn point_and_line_draws_truncate_at_the_quad_budget() {
    let prog = red();
    let st = state(128, 128);
    let point = |size: f32| {
        let mut v = vertex(0.0, 0.0, 0.0, 1.0);
        v.point_size = size;
        v
    };
    // 4096 max-size points is the 121k x 64x64 CPU-bomb shape; the cap is lowered
    // here so the test proves truncation without shading millions of quads.
    let points: Vec<ClipVertex> = (0..4096).map(|_| point(MAX_POINT_SIZE)).collect();
    let mut raster = Rasterizer::new();
    raster.set_max_point_line_quads(32);
    let mut vm = ShaderVm::new();
    let mut t = target(128, 128);
    raster.draw_primitives(
        PrimitiveMode::Points,
        &points,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.last_draw_oom(),
        "point draw must stop at the quad cap"
    );
    assert_eq!(
        pixel(&t, 32, 32),
        [255, 0, 0, 255],
        "the first quads must still shade"
    );

    // 256 long segments would shade 32k line fragments; the cap stops the first one.
    let mut lines = Vec::new();
    for y in 0..256i32 {
        lines.push(vertex(clip_x(0, 128), clip_y(y % 128, 128), 0.0, 1.0));
        lines.push(vertex(clip_x(128, 128), clip_y(y % 128, 128), 0.0, 1.0));
    }
    let mut raster = Rasterizer::new();
    raster.set_max_point_line_quads(32);
    let mut t = target(128, 128);
    raster.draw_primitives(
        PrimitiveMode::Lines,
        &lines,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.last_draw_oom(),
        "line draw must stop at the quad cap"
    );
    assert_eq!(
        pixel(&t, 0, 0),
        [255, 0, 0, 255],
        "the first fragments must still shade"
    );

    // Negative control: a small point fits the cap and reports no OOM.
    let mut raster = Rasterizer::new();
    raster.set_max_point_line_quads(32);
    let mut t = target(128, 128);
    raster.draw_primitives(
        PrimitiveMode::Points,
        &[point(4.0)],
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(!raster.last_draw_oom(), "small point draw must fit the cap");
}

/// Solid and VM opaque draws must store alpha 255 on written pixels only.
#[test]
pub(super) fn force_opaque_alpha_opaque_paths_write_255() {
    const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb, 0.25); }
"#;
    let solid = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
    let vm = program(VS_VARY, FS);
    let quad = translucent_quad(8, 8, (0, 0, 4, 8), 0.0, [1.0, 0.0, 0.0, 1.0]);
    // A depthless target keeps `needs_depth` false, so the solid draw takes the packed
    // byte path and the VM draw takes the untested opaque batch.
    let plain_target = || RenderTarget::new(8, 8, false, false).expect("render target");
    for prog in [&solid, &vm] {
        let mut st = state(8, 8);
        st.force_opaque_alpha = true;
        let mut t = plain_target();
        draw(PrimitiveMode::Triangles, &quad, prog, &st, &mut t);
        assert_eq!(pixel(&t, 1, 4), [255, 0, 0, 255], "forced opaque alpha");
        assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0], "untouched pixel changed");

        // Negative control: the shader's 0.25 alpha survives when nothing forces it.
        let mut plain = state(8, 8);
        plain.force_opaque_alpha = false;
        let mut t = plain_target();
        draw(PrimitiveMode::Triangles, &quad, prog, &plain, &mut t);
        assert_eq!(
            pixel(&t, 1, 4)[3],
            64,
            "shader alpha must survive when not forced"
        );
    }
}

/// The SIMD alpha-blend path must store alpha 255 while keeping the blended RGB.
#[test]
pub(super) fn force_opaque_alpha_blend_path_writes_255() {
    let prog = alpha_program(false);
    let verts = translucent_quad(8, 8, (0, 0, 4, 8), 0.0, [1.0, 0.0, 0.0, 0.5]);
    let mut st = state(8, 8);
    st.blend = src_alpha_blend(false);
    st.force_opaque_alpha = true;
    let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 1, 4), [128, 0, 0, 255], "forced blend alpha");
    assert_eq!(pixel(&t, 6, 4), [0, 0, 0, 0], "untouched pixel changed");

    st.force_opaque_alpha = false;
    let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(
        pixel(&t, 1, 4),
        [128, 0, 0, 64],
        "blend alpha without the flag"
    );
}

/// The discard fast path must force alpha only on surviving lanes.
#[test]
pub(super) fn force_opaque_alpha_discard_path_writes_255() {
    let prog = alpha_program(true);
    let left = [1.0, 0.0, 0.0, 0.0];
    let right = [1.0, 0.0, 0.0, 0.5];
    let verts = [
        varying(clip_x(0, 8), clip_y(0, 8), 0.0, 1.0, &left),
        varying(clip_x(8, 8), clip_y(0, 8), 0.0, 1.0, &right),
        varying(clip_x(8, 8), clip_y(8, 8), 0.0, 1.0, &right),
        varying(clip_x(0, 8), clip_y(0, 8), 0.0, 1.0, &left),
        varying(clip_x(8, 8), clip_y(8, 8), 0.0, 1.0, &right),
        varying(clip_x(0, 8), clip_y(8, 8), 0.0, 1.0, &left),
    ];
    let mut st = state(8, 8);
    st.depth = depth_state();
    st.force_opaque_alpha = true;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(
        pixel(&t, 1, 4),
        [0, 0, 0, 0],
        "discarded lane must stay untouched"
    );
    assert_eq!(pixel(&t, 6, 4)[3], 255, "forced discard alpha");

    st.force_opaque_alpha = false;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    let kept = pixel(&t, 6, 4)[3];
    assert!(
        kept > 0 && kept < 255,
        "shader alpha must survive when not forced: {kept}"
    );
    assert_eq!(
        pixel(&t, 1, 4),
        [0, 0, 0, 0],
        "discarded lane must stay untouched"
    );
}

/// Points and lines commit through `shade_one`, which must force alpha too.
#[test]
pub(super) fn force_opaque_alpha_points_and_lines_write_255() {
    let prog = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
    let mut st = state(8, 8);
    st.force_opaque_alpha = true;
    let mut p = vertex(0.0, 0.0, 0.0, 1.0);
    p.point_size = 4.0;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
    assert_eq!(pixel(&t, 3, 3), [255, 0, 0, 255], "forced point alpha");
    assert_eq!(pixel(&t, 0, 0), [0, 0, 0, 0], "untouched pixel changed");

    let line = [vertex(-1.0, 0.0, 0.0, 1.0), vertex(1.0, 0.0, 0.0, 1.0)];
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &line, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255], "forced line alpha");
    assert_eq!(pixel(&t, 4, 3), [0, 0, 0, 0], "untouched pixel changed");

    st.force_opaque_alpha = false;
    let mut t = target(8, 8);
    draw(PrimitiveMode::Points, &[p], &prog, &st, &mut t);
    assert_eq!(pixel(&t, 3, 3)[3], 64, "point alpha without the flag");
    let mut t = target(8, 8);
    draw(PrimitiveMode::Lines, &line, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 4, 4)[3], 64, "line alpha without the flag");
}

/// A forced opaque write leaves `a = 255` for a later `DST_ALPHA` factor to read.
#[test]
pub(super) fn force_opaque_alpha_feeds_later_dst_alpha_blend() {
    let red = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 0.25]));
    let blue = program(VS_BASIC, &fs_const([0.0, 0.0, 1.0, 0.25]));
    let keep_dst = BlendState {
        enabled: true,
        src_rgb: BlendFactor::Zero,
        dst_rgb: BlendFactor::One,
        src_alpha: BlendFactor::Zero,
        dst_alpha: BlendFactor::One,
        ..BlendState::default()
    };
    let render = |force: bool| {
        let mut st = state(8, 8);
        st.force_opaque_alpha = force;
        let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
        draw(
            PrimitiveMode::Triangles,
            &left_half_quad(),
            &red,
            &st,
            &mut t,
        );
        st.force_opaque_alpha = false;
        st.blend = keep_dst;
        draw(
            PrimitiveMode::Triangles,
            &left_half_quad(),
            &blue,
            &st,
            &mut t,
        );
        t
    };
    let opaque = render(true);
    assert_eq!(
        pixel(&opaque, 1, 4),
        [255, 0, 0, 255],
        "stored dst alpha must be 255"
    );
    assert_eq!(
        pixel(&opaque, 6, 4),
        [0, 0, 0, 0],
        "untouched pixel changed"
    );
    // Negative control: a shader alpha left in the buffer drives the later factor.
    let translucent = render(false);
    assert_eq!(
        pixel(&translucent, 1, 4)[3],
        64,
        "dst alpha must be the stored 0.25"
    );
}

/// Barycentrics of one sample point, matching the per-quad edge evaluation order.
pub(super) fn bary(tri: &PreparedTri, x: f32, y: f32) -> [f32; 3] {
    let e = tri.edges();
    let e0 = x * e[0].a + (y * e[0].b + e[0].c);
    let e1 = x * e[1].a + (y * e[1].b + e[1].c);
    let e2 = x * e[2].a + (y * e[2].b + e[2].c);
    [e1 * tri.inv_area, e2 * tri.inv_area, e0 * tri.inv_area]
}

/// The two-weight form needs the `v0 * (1 / gl_FragCoord.w)` base term: dropping it
/// (assuming `pw0 + pw1 + pw2 == 1`) inverts a perspective varying.
#[test]
pub(super) fn perspective_two_weight_needs_the_base_term() {
    let prog = program2(VS_P, FS_P);
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0]),
        varying(3.0, -3.0, 0.0, 2.0, &[0.0]),
        varying(-3.0, 3.0, 0.0, 4.0, &[0.0]),
    ];
    let mut st = state(8, 8);
    st.depth = depth_state();
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(8, 8);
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
    let tri = raster.tris[0];
    let w = bary(&tri, 2.5, 3.5);
    let inv_w = w[0] * tri.inv_w[0] + w[1] * tri.inv_w[1] + w[2] * tri.inv_w[2];
    let inv_inv_w = 1.0 / inv_w;
    let pw1 = w[1] * inv_inv_w;
    let pw2 = w[2] * inv_inv_w;
    let (a, b, c) = (1.0 * tri.inv_w[0], 0.0, 0.0);
    let exact = a * inv_inv_w + (b - a) * pw1 + (c - a) * pw2;
    let naive = a + (b - a) * pw1 + (c - a) * pw2;
    assert!(
        (exact - naive).abs() > 0.1,
        "case must separate the forms: {exact} vs {naive}"
    );
    let got = pixel(&fast, 2, 3)[0] as i32;
    let want = pack_u8(exact) as i32;
    assert!((got - want).abs() <= 1, "rendered {got}, want {want}");
    assert!(
        (got - pack_u8(naive) as i32).abs() > 1,
        "naive identity must not match"
    );
    // The generic tile path must agree byte for byte on the same varying.
    let generic = render_untested(&prog, &generic_state(st), &verts, 8, 8);
    assert_identical(&fast, &generic);
}

/// The pre-scaled two-weight form must stay within one 8-bit step of the old
/// premultiplied three-term form, including triangles with extreme `w` ratios.
#[test]
pub(super) fn normalized_weights_match_the_premultiplied_form_within_one_lsb() {
    let w_sets = [
        [1.0f32, 2.0, 4.0],
        [0.5, 3.0, 17.0],
        [1.0, 1.0001, 1.0002],
        [0.01, 1.0, 100.0],
    ];
    let values = [
        [1.0f32, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.25, 0.5, 0.75],
        [1.0, 1.0, 1.0],
    ];
    let samples = [
        (0.0f32, 0.0f32),
        (0.5, 0.5),
        (0.25, 0.5),
        (0.75, 0.25),
        (0.1, 0.8),
    ];
    let mut worst = 0i32;
    for iw in w_sets {
        for v in values {
            for (b0, b1) in samples {
                let w = [b0, b1, 1.0 - b0 - b1];
                let inv_w = w[0] * iw[0] + w[1] * iw[1] + w[2] * iw[2];
                let inv_inv_w = 1.0 / inv_w;
                let a = v[0] * iw[0];
                let d1 = v[1] * iw[1] - a;
                let d2 = v[2] * iw[2] - a;
                let old = a * inv_inv_w + d1 * (w[1] * inv_inv_w) + d2 * (w[2] * inv_inv_w);
                // Same association as the raster loop: pre-scaled delta times `pw`.
                let new = v[0]
                    + ((v[1] - v[0]) * iw[1]) * (w[1] * inv_inv_w)
                    + ((v[2] - v[0]) * iw[2]) * (w[2] * inv_inv_w);
                let delta = (pack_u8(old) as i32 - pack_u8(new) as i32).abs();
                worst = worst.max(delta);
                assert!(
                    delta <= 1,
                    "old {old} new {new} for iw {iw:?} v {v:?} w {w:?}"
                );
            }
        }
    }
    assert_eq!(
        worst, 0,
        "pre-scaled form must be bit-identical, got {worst} LSB"
    );
}

/// The sampled-opaque path divides the two-weight plane by `1/w`; an affine
/// interpolation of the same UVs would land on a different texel.
#[test]
pub(super) fn sampled_opaque_perspective_uv_matches_the_plane() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;
    let prog = program(VS, FS);
    assert!(
        matches!(
            prog.fs.reflection.trivial,
            Some(TrivialFragment::Sampled2D { .. })
        ),
        "fragment shader is not a Sampled2D trivial pattern"
    );
    let st = state(8, 8);
    let corner = |x: f32, y: f32, w: f32, u: f32, v: f32| varying(x, y, 0.0, w, &[u, v]);
    // `u = 1` at both `w != 1` vertices, so the value is independent of the winding swap.
    let verts = [
        corner(-1.0, -1.0, 1.0, 0.0, 1.0),
        corner(3.0, -3.0, 2.0, 1.0, 1.0),
        corner(-3.0, 3.0, 4.0, 1.0, 0.0),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &UvSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(raster.tris.len(), 1);
    let tri = raster.tris[0];
    let w = bary(&tri, 2.5, 3.5);
    let inv_w = w[0] * tri.inv_w[0] + w[1] * tri.inv_w[1] + w[2] * tri.inv_w[2];
    let u_num = 0.0 * tri.inv_w[0] * w[0] + tri.inv_w[1] * w[1] + tri.inv_w[2] * w[2];
    let exact_u = u_num / inv_w;
    let got = pixel(&t, 2, 3)[0] as i32;
    let want = pack_u8(exact_u) as i32;
    assert!((got - want).abs() <= 1, "u = {got}, want {want}");
    // Negative control: the affine (unprojected) barycentric value is a different texel.
    assert!(
        (got - pack_u8(w[1] + w[2]) as i32).abs() > 1,
        "affine u must not match"
    );
}

/// A VM-path shader that passes the varying alpha through, so blending sees it.
pub(super) fn varying_program() -> CompiledProgram {
    const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
    program(VS_VARY, FS)
}

/// One draw call in a differential sequence.
pub(super) struct TestDraw<'a> {
    pub(super) mode: PrimitiveMode,
    pub(super) verts: &'a [ClipVertex],
    pub(super) prog: &'a CompiledProgram,
    pub(super) state: &'a DrawState,
}

/// Renders `draws` on one target, optionally forcing the per-pixel untiled path.
pub(super) fn render_sequence(
    w: u32,
    h: u32,
    force_untiled: bool,
    setup: impl Fn(&mut RenderTarget),
    draws: &[TestDraw<'_>],
) -> (RenderTarget, usize) {
    let mut t = target(w, h);
    setup(&mut t);
    let mut raster = Rasterizer::new();
    raster.set_force_untiled(force_untiled);
    let mut vm = ShaderVm::new();
    let mut rows = 0;
    for draw in draws {
        raster.draw_primitives(
            draw.mode,
            draw.verts,
            draw.prog,
            &[],
            &NullSampler,
            draw.state,
            &mut t,
            &mut vm,
        );
        rows = raster.store_rows_written;
    }
    (t, rows)
}

/// Asserts the tiled path (dirty-row stores, clean-tile loads) matches the per-pixel path.
pub(super) fn assert_tiled_matches_untiled(
    w: u32,
    h: u32,
    setup: impl Fn(&mut RenderTarget) + Copy,
    draws: &[TestDraw<'_>],
) -> (RenderTarget, usize) {
    let (tiled, rows) = render_sequence(w, h, false, setup, draws);
    let (untiled, _) = render_sequence(w, h, true, setup, draws);
    assert_identical(&tiled, &untiled);
    (tiled, rows)
}

pub(super) fn blend_src_alpha() -> BlendState {
    BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    }
}
