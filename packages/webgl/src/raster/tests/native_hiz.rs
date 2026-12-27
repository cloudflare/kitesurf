// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

pub(super) const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

/// Renders one textured triangle with a caller-provided sampler and uniforms.
pub(super) fn render_textured(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    uniforms: &[f32],
    force_vm: bool,
) -> RenderTarget {
    let mut t = target(64, 64);
    let mut raster = Rasterizer::new();
    raster.set_force_vm(force_vm);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        verts,
        prog,
        uniforms,
        &UvSampler,
        st,
        &mut t,
        &mut vm,
    );
    t
}

/// A `v_uv` quad covering the target, with the sampler's UVs at its corners.
pub(super) fn uv_quad() -> [ClipVertex; 6] {
    let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, -0.25, 1.0, &[u, v]);
    [
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, -1.0, 1.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, 1.0, 0.0, 0.0),
    ]
}

#[test]
pub(super) fn native_textured_rgb_const_alpha_is_bit_identical_to_the_vm() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb, 0.25); }
"#;
    let prog = program(VS_UV, FS);
    let kernel = fast_kernels::recognize(&prog, true);
    assert!(
        matches!(
            kernel,
            Some(NativeFragKernel::TexturedModulated {
                color: fast_kernels::ColorMod::SampleRgbConstAlpha(a),
                ..
            }) if (a - 0.25).abs() < 1e-9
        ),
        "kernel not recognized: {kernel:?}"
    );
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let native = render_textured(&prog, &st, &verts, &[], false);
    let reference = render_textured(&prog, &st, &verts, &[], true);
    assert_identical(&native, &reference);
    assert_eq!(
        pixel(&native, 32, 32)[3],
        64,
        "literal alpha must land in the tile"
    );
}

#[test]
pub(super) fn native_textured_affine_is_bit_identical_to_the_vm() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_scale;
uniform vec4 u_bias;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_scale + u_bias; }
"#;
    let prog = program(VS_UV, FS);
    let kernel = fast_kernels::recognize(&prog, true);
    assert!(
        matches!(
            kernel,
            Some(NativeFragKernel::TexturedModulated {
                color: fast_kernels::ColorMod::Affine { .. },
                ..
            })
        ),
        "kernel not recognized: {kernel:?}"
    );
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let uniforms = [0.5f32, 0.25, 0.75, 1.0, 0.125, 0.375, 0.5, 0.0];
    let native = render_textured(&prog, &st, &verts, &uniforms, false);
    let reference = render_textured(&prog, &st, &verts, &uniforms, true);
    assert_identical(&native, &reference);
}

/// Six vertices of an axis-aligned quad over top-down pixels `[x0, x1) x [y0, y1)` of a
/// 64x64 target, at clip `z`.
pub(super) fn pixel_quad(x0: i32, y0: i32, x1: i32, y1: i32, z: f32) -> [ClipVertex; 6] {
    let cx = |x: i32| (x as f32 / 64.0) * 2.0 - 1.0;
    let cy = |y: i32| 1.0 - (y as f32 / 64.0) * 2.0;
    let (l, r, t, b) = (cx(x0), cx(x1), cy(y0), cy(y1));
    [
        vertex(l, t, z, 1.0),
        vertex(r, t, z, 1.0),
        vertex(r, b, z, 1.0),
        vertex(l, t, z, 1.0),
        vertex(r, b, z, 1.0),
        vertex(l, b, z, 1.0),
    ]
}

/// A deferred whole-plane depth clear must leave every untouched row of a partially drawn
/// tile holding the clear value, not the previous frame's stale depth.
#[test]
pub(super) fn deferred_depth_clear_keeps_untouched_rows_of_a_partial_tile() {
    let prog = red();
    let mut st = state(64, 64);
    st.depth = depth_state();
    // Top-left 8x8 pixels of tile (0, 0), at clip z 0.0 (window depth 0.5).
    let verts = pixel_quad(0, 0, 8, 8, 0.0);
    let render = |defer: bool| {
        let mut t = target(64, 64);
        t.clear_depth(0.9, true, None);
        if !defer {
            t.materialize_depth();
        }
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        t.materialize_depth();
        t
    };
    let deferred = render(true);
    let reference = render(false);
    assert_identical(&deferred, &reference);
    let depth = deferred.depth.as_ref().unwrap();
    assert_eq!(depth[0], 0.5, "the drawn fragment must win");
    assert_eq!(
        depth[16], 0.9,
        "untouched row of a partially drawn tile is stale"
    );
    assert_eq!(depth[40 * 64 + 40], 0.9, "an untouched tile is stale");
}

/// The same invariant for stencil: a partial draw must not leave stale bytes in the
/// untouched rows of the tile it touched.
#[test]
pub(super) fn deferred_stencil_clear_keeps_untouched_rows_of_a_partial_tile() {
    let prog = red();
    let mut st = state(64, 64);
    let replace = StencilFace {
        zpass: StencilOp::Replace,
        ref_val: 0x07,
        ..StencilFace::default()
    };
    st.stencil = StencilState {
        enabled: true,
        front: replace,
        back: replace,
    };
    let verts = pixel_quad(0, 0, 8, 8, 0.0);
    let render = |defer: bool| {
        let mut t = target(64, 64);
        t.clear_stencil(0x2A, 0xFF, None);
        if !defer {
            t.materialize_stencil();
        }
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        t.materialize_stencil();
        t
    };
    let deferred = render(true);
    let reference = render(false);
    assert_identical(&deferred, &reference);
    let stencil = deferred.stencil.as_ref().unwrap();
    assert_eq!(stencil[0], 0x07, "the drawn fragment must win");
    assert_eq!(
        stencil[16], 0x2A,
        "untouched row of a partially drawn tile is stale"
    );
}

/// A second deferred clear replaces the previous frame's depth everywhere it was not
/// redrawn, which a stale plane would report as the first frame's value.
#[test]
pub(super) fn a_second_deferred_clear_replaces_the_previous_frame() {
    let prog = red();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let mut t = target(64, 64);
    t.clear_depth(0.95, true, None);
    draw(
        PrimitiveMode::Triangles,
        &pixel_quad(0, 0, 8, 8, 0.0),
        &prog,
        &st,
        &mut t,
    );
    t.clear_depth(0.9, true, None);
    // Only tile (1, 0) is redrawn after the second clear.
    draw(
        PrimitiveMode::Triangles,
        &pixel_quad(32, 0, 40, 8, 0.0),
        &prog,
        &st,
        &mut t,
    );
    t.materialize_depth();
    let depth = t.depth.as_ref().unwrap();
    assert_eq!(depth[0], 0.9, "the first frame's depth must be gone");
    assert_eq!(depth[32], 0.5, "the second frame's fragment must land");
    assert_eq!(
        depth[32 * 64 + 48],
        0.9,
        "an untouched tile must hold the new clear"
    );
}

/// The kernel cached at link time must shade exactly like the per-draw recognition path,
/// including the depth-only substitution for a fully masked color write.
#[test]
pub(super) fn cached_fast_kernel_matches_per_draw_recognition() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
    let prog = program(VS_UV, FS);
    let kernel = fast_kernels::recognize(&prog, true);
    assert!(kernel.is_some(), "the textured kernel must be recognized");
    let uniforms = [0.5f32, 0.25, 0.75, 1.0];
    let render = |cached: Option<Option<&NativeFragKernel>>, mask: [bool; 4]| {
        let mut st = state(64, 64);
        st.depth = depth_state();
        st.color_mask = mask;
        let verts = uv_quad();
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        match cached {
            Some(kernel) => {
                let (flat, stride) = compact_verts(&verts, &prog);
                raster.draw_primitives_cached(
                    PrimitiveMode::Triangles,
                    &flat,
                    stride,
                    &prog,
                    &uniforms,
                    &UvSampler,
                    &st,
                    &mut t,
                    &mut vm,
                    kernel,
                )
            }
            None => raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &uniforms,
                &UvSampler,
                &st,
                &mut t,
                &mut vm,
            ),
        }
        (t, raster.native_kernel.is_some())
    };
    let cached = Some(kernel.as_ref());
    for mask in [[true; 4], [false; 4]] {
        let (uncached, uncached_native) = render(None, mask);
        let (cached_target, cached_native) = render(cached, mask);
        assert_identical(&uncached, &cached_target);
        assert!(
            uncached_native,
            "uncached draw recognizes into the reusable slot"
        );
        assert!(
            !cached_native,
            "a cached draw borrows the kernel without copying it"
        );
        // A cached miss disables the native kernel instead of recognizing again.
        let (miss_target, miss_native) = render(Some(None), mask);
        assert_identical(&uncached, &miss_target);
        assert!(!miss_native, "a cached miss must not recognize again");
    }
}

#[test]
pub(super) fn native_textured_modulated_is_bit_identical_to_the_vm() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
    let prog = program(VS_UV, FS);
    let mut st = state(64, 64);
    st.depth = depth_state();
    let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, -0.25, 1.0, &[u, v]);
    let verts = [
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, -1.0, 1.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, 1.0, 0.0, 0.0),
    ];
    let uniforms = [0.5f32, 0.25, 0.75, 1.0];
    let render = |force_vm: bool| {
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        raster.set_force_vm(force_vm);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &uniforms,
            &UvSampler,
            &st,
            &mut t,
            &mut vm,
        );
        t
    };
    let native = render(false);
    let reference = render(true);
    assert_identical(&native, &reference);
}

#[test]
pub(super) fn native_depth_only_writes_exact_depth_and_no_color() {
    let prog = red();
    let mut st = state(64, 64);
    st.depth = depth_state();
    st.color_mask = [false; 4];
    let verts = fullscreen(-0.5);
    let native = render_program(&prog, &st, &verts, 64, 64, false);
    let reference = render_program(&prog, &st, &verts, 64, 64, true);
    assert_identical(&native, &reference);
    assert!(
        native.primary_rgba8().unwrap().iter().all(|b| *b == 0),
        "depth-only draw must not write color"
    );
    assert!(
        native.depth.as_ref().unwrap().iter().any(|z| *z < 1.0),
        "depth-only draw must write depth"
    );
}

pub(super) fn grid_quad(n: i32, z: f32, color: [f32; 4]) -> Vec<ClipVertex> {
    let mut out = Vec::new();
    let step = 2.0 / n as f32;
    for iy in 0..n {
        for ix in 0..n {
            let x0 = -1.0 + ix as f32 * step;
            let x1 = x0 + step;
            let y0 = -1.0 + iy as f32 * step;
            let y1 = y0 + step;
            let a = varying(x0, y0, z, 1.0, &color);
            let b = varying(x1, y0, z, 1.0, &color);
            let c = varying(x1, y1, z, 1.0, &color);
            let d = varying(x0, y1, z, 1.0, &color);
            out.extend_from_slice(&[a, b, c, a, c, d]);
        }
    }
    out
}

#[test]
pub(super) fn hiz_rejects_a_fully_occluded_tile_draw() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let near = grid_quad(2, -0.5, [1.0, 0.0, 0.0, 1.0]);
    let far = grid_quad(4, 0.5, [0.0, 1.0, 0.0, 1.0]);
    let mut t = target(64, 64);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &near,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.store_rows_written > 0,
        "the near draw must store its rows"
    );
    let color = t.primary_rgba8().unwrap().to_vec();
    let depth = t.depth.clone().unwrap();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &far,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(
        raster.store_rows_written, 0,
        "Hi-Z must reject the occluded far draw"
    );
    // The persisted whole-tile bound may reject the draw before the per-block walk.
    assert!(
        raster.cache.hiz_skips > 0 || raster.hiz_tiles_skipped > 0,
        "the 8x8 bound must skip quads or the whole tile"
    );
    assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
    assert_eq!(t.depth.as_ref().unwrap(), &depth);
    let (reference, _) = render_sequence(
        64,
        64,
        true,
        |_| {},
        &[
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &near,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &far,
                prog: &prog,
                state: &st,
            },
        ],
    );
    assert_identical(&t, &reference);
}

#[test]
pub(super) fn hiz_band_skip_matches_untiled_on_odd_height() {
    let prog = untested_program();
    let mut st = state(64, 37);
    st.depth = depth_state();
    let far = grid_quad(4, 0.5, [0.0, 1.0, 0.0, 1.0]);
    let near = grid_quad(4, -0.5, [1.0, 0.0, 0.0, 1.0]);
    let render = |corrupt: bool| {
        let mut t = target(64, 37);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        for (verts, corrupt) in [(&far, false), (&near, corrupt)] {
            raster.cache.corrupt_hiz = corrupt;
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                verts,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
        }
        (t, raster.cache.hiz_skips, raster.hiz_tiles_skipped)
    };
    let (correct, _, _) = render(false);
    let (corrupted, skips, tiles_skipped) = render(true);
    assert!(
        skips > 0 || tiles_skipped > 0,
        "the corrupt bound must skip the near draw"
    );
    assert_ne!(pixel(&corrupted, 32, 36), pixel(&correct, 32, 36));
    let (reference, _) = render_sequence(
        64,
        37,
        true,
        |_| {},
        &[
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &far,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &near,
                prog: &prog,
                state: &st,
            },
        ],
    );
    assert_identical(&correct, &reference);
}

#[test]
pub(super) fn hiz_bound_corruption_would_flip_the_reject_decision() {
    let mut cache = TileCache::default();
    for y in 0..32usize {
        for x in 0..32usize {
            cache.depth[y * TILE_STRIDE + x] = (x + y) as f32 / 100.0;
        }
    }
    assert!(compute_hiz(&mut cache, 0, 32));
    let block0 = cache.hiz_max[0];
    assert!((block0 - 0.14).abs() < 1e-6, "block 0 max {block0}");
    // A triangle behind the block is rejected; one in front is not.
    assert!(hiz_rejects(0.15, block0, false));
    assert!(!hiz_rejects(0.05, block0, false));
    // Negative control: a corrupt 0.0 bound wrongly rejects the nearer triangle.
    assert!(hiz_rejects(0.05, 0.0, false));
}

#[test]
pub(super) fn hiz_tightening_stays_off_for_a_discard_draw() {
    const VS_META: &str = r#"
precision highp float;
attribute vec2 a_pos;
varying vec2 v_meta;
void main() { v_meta = a_pos; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
precision highp float;
varying vec2 v_meta;
void main() {
    if (v_meta.x * v_meta.y < 0.0) discard;
    gl_FragColor = vec4(v_meta.y > 0.0 ? 1.0 : 0.0, v_meta.y < 0.0 ? 1.0 : 0.0, 0.0, 1.0);
}
"#;
    let prog = program(VS_META, FS);
    assert!(prog.fs.reflection.uses_discard);
    let mut st = state(64, 64);
    st.depth = depth_state();
    // Triangle A (side +1) discards its left half and writes depth on the right.
    // Triangle B (side -1) discards its right half and must draw the left, where the
    // clear depth still lets it through. A discard draw may not tighten `hiz_max`.
    let tri = |z: f32, side: f32| {
        [
            varying(-1.0, -1.0, z, 1.0, &[-1.0, side]),
            varying(3.0, -1.0, z, 1.0, &[3.0, side]),
            varying(-1.0, 3.0, z, 1.0, &[-1.0, side]),
        ]
    };
    let mut verts = Vec::new();
    verts.extend_from_slice(&tri(-0.5, 1.0));
    verts.extend_from_slice(&tri(-0.4, -1.0));
    let (tiled, _) = render_sequence(
        64,
        64,
        false,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    let (untiled, _) = render_sequence(
        64,
        64,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&tiled, &untiled);
    assert_eq!(
        pixel(&tiled, 8, 32),
        [0, 255, 0, 255],
        "B must draw the left half"
    );
    assert_eq!(
        pixel(&tiled, 56, 32),
        [255, 0, 0, 255],
        "A must draw the right half"
    );
}

#[test]
pub(super) fn corrupt_hiz_bound_changes_the_rendered_pixels() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let far = grid_quad(4, 0.5, [0.0, 0.0, 1.0, 1.0]);
    let near = grid_quad(4, -0.5, [1.0, 0.0, 0.0, 1.0]);
    let render = |corrupt: bool| {
        let mut t = target(64, 64);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &far,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        raster.cache.corrupt_hiz = corrupt;
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &near,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        assert!(
            raster.cache.hiz_skips > 0 || !corrupt,
            "the corrupt bound must skip quads"
        );
        t
    };
    let correct = render(false);
    let corrupted = render(true);
    assert_eq!(
        pixel(&correct, 32, 32),
        [255, 0, 0, 255],
        "near draw must win"
    );
    assert_ne!(
        pixel(&corrupted, 32, 32),
        pixel(&correct, 32, 32),
        "a 0.0 bound would wrongly reject the near draw"
    );
}

/// A full-screen triangle on the VM path at window depth `(z * 0.5 + 0.5)`.
pub(super) fn untested_fullscreen(z: f32, color: [f32; 4]) -> [ClipVertex; 3] {
    [
        varying(-1.0, -1.0, z, 1.0, &color),
        varying(3.0, -1.0, z, 1.0, &color),
        varying(-1.0, 3.0, z, 1.0, &color),
    ]
}

/// Runs `draws` on one tiled rasterizer, returning the target and per-draw tile skips.
pub(super) fn tiled_tile_skips(
    w: u32,
    h: u32,
    draws: &[TestDraw<'_>],
) -> (RenderTarget, Vec<usize>) {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut skips = Vec::new();
    for d in draws {
        raster.draw_primitives(
            d.mode,
            d.verts,
            d.prog,
            &[],
            &NullSampler,
            d.state,
            &mut t,
            &mut vm,
        );
        skips.push(raster.hiz_tiles_skipped);
    }
    (t, skips)
}

#[test]
pub(super) fn persistent_hiz_skips_occluded_tiles_across_draws() {
    let prog = untested_program();
    let mut base = state(64, 64);
    base.depth = depth_state();
    let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
    let back = untested_fullscreen(0.6, [0.0, 1.0, 0.0, 1.0]); // window 0.8
    let blended = untested_fullscreen(0.6, [0.0, 0.0, 1.0, 1.0]);
    for func in [CompareFunc::Less, CompareFunc::Lequal] {
        let mut st = base;
        st.depth.func = func;
        let mut st_blend = st;
        st_blend.blend = blend_src_alpha();
        let draws = [
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &front,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &back,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &blended,
                prog: &prog,
                state: &st_blend,
            },
        ];
        let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
        assert_eq!(
            skips[0], 0,
            "{func:?}: the first draw has no persisted bound"
        );
        assert!(
            skips[1] > 0,
            "{func:?}: the occluded opaque draw must skip tiles"
        );
        assert!(
            skips[2] > 0,
            "{func:?}: the occluded blended draw must skip tiles"
        );
        assert_eq!(
            pixel(&tiled, 32, 32),
            [255, 0, 0, 255],
            "{func:?}: front must survive"
        );
        let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
        assert_identical(&tiled, &reference);
    }
}

#[test]
pub(super) fn persistent_hiz_never_rejects_a_nearer_draw() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
    let near = untested_fullscreen(-0.9, [0.0, 1.0, 0.0, 1.0]); // window 0.05
    let draws = [
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &front,
            prog: &prog,
            state: &st,
        },
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &near,
            prog: &prog,
            state: &st,
        },
    ];
    let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
    assert_eq!(skips[1], 0, "a nearer draw must not be rejected");
    assert_eq!(
        pixel(&tiled, 32, 32),
        [0, 255, 0, 255],
        "the nearer draw must overwrite"
    );
    let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
    assert_identical(&tiled, &reference);
}

#[test]
pub(super) fn greater_depth_draw_invalidates_the_persistent_bound() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let mut greater = st;
    greater.depth.func = CompareFunc::Greater;
    let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
    let raised = untested_fullscreen(0.8, [0.0, 1.0, 0.0, 1.0]); // window 0.9
    let middle = untested_fullscreen(0.0, [0.0, 0.0, 1.0, 1.0]); // window 0.5
    let draws = [
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &front,
            prog: &prog,
            state: &st,
        },
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &raised,
            prog: &prog,
            state: &greater,
        },
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &middle,
            prog: &prog,
            state: &st,
        },
    ];
    let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
    assert_eq!(
        skips[2], 0,
        "a GREATER draw must drop the bound, not leave a stale one"
    );
    assert_eq!(
        pixel(&tiled, 32, 32),
        [0, 0, 255, 255],
        "the middle draw must beat 0.9"
    );
    let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
    assert_identical(&tiled, &reference);
}

#[test]
pub(super) fn polygon_offset_never_falsely_rejects() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let mut offset = st;
    offset.polygon_offset_enabled = true;
    offset.polygon_offset_units = -2_000_000.0;
    // Raw window 0.25, but the negative offset pulls it in front of 0.2.
    let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
    let shifted = untested_fullscreen(-0.5, [0.0, 1.0, 0.0, 1.0]);
    let draws = [
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &front,
            prog: &prog,
            state: &st,
        },
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &shifted,
            prog: &prog,
            state: &offset,
        },
    ];
    let (tiled, skips) = tiled_tile_skips(64, 64, &draws);
    assert_eq!(
        skips[1], 0,
        "the polygon offset must be part of the lower bound"
    );
    assert_eq!(
        pixel(&tiled, 32, 32),
        [0, 255, 0, 255],
        "the offset draw must pass 0.2"
    );
    let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
    assert_identical(&tiled, &reference);
}

#[test]
pub(super) fn scissored_clear_drops_the_persistent_bound() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let front = untested_fullscreen(-0.6, [1.0, 0.0, 0.0, 1.0]); // window 0.2
    let over_clear = untested_fullscreen(-0.2, [0.0, 1.0, 0.0, 1.0]); // window 0.4
    let clear = Rect {
        x: 0,
        y: 56,
        w: 8,
        h: 8,
    }; // GL bottom-left: top-down (0, 0)
    let mut t = target(64, 64);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &front,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        t.tile_hiz_max(0, 0).is_some(),
        "the front draw must persist a bound"
    );
    // Raise one 8x8 corner to 0.5; the tile's old 0.2 bound is now wrong.
    t.clear_depth(0.5, true, Some(clear));
    assert_eq!(
        t.tile_hiz_max(0, 0),
        None,
        "a scissored clear must drop the bound"
    );
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &over_clear,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(
        pixel(&t, 4, 4),
        [0, 255, 0, 255],
        "the draw must fill the cleared corner"
    );
    // Reference: the same clear between draws on the per-pixel path.
    let mut reference = target(64, 64);
    let mut untiled = Rasterizer::new();
    untiled.set_force_untiled(true);
    let mut vm = ShaderVm::new();
    untiled.draw_primitives(
        PrimitiveMode::Triangles,
        &front,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut reference,
        &mut vm,
    );
    reference.clear_depth(0.5, true, Some(clear));
    untiled.draw_primitives(
        PrimitiveMode::Triangles,
        &over_clear,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut reference,
        &mut vm,
    );
    assert_identical(&t, &reference);
}

#[test]
pub(super) fn native_textured_kernel_shades_coarse_vrs() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * vec4(0.75); }
"#;
    let prog = program(VS_UV, FS);
    assert!(
        prog.fs.reflection.trivial.is_none(),
        "the modulated shader is not trivial"
    );
    assert!(
        recognize_fast_kernel(&prog, true, true).is_some_and(NativeFragKernel::writes_color),
        "the test needs a native color kernel"
    );
    let tex = rgba_texture(64, 64, true);
    let bound = coarse_samplers(&tex);
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
    assert!(
        pushed > 0,
        "the native kernel must still pack coarse VRS quads"
    );
    assert_vrs_parity(&exact, &vrs, 42.0);
}

/// Throughput probe for the cross-draw 8x8 bound: one front grid draw, then 32 fully
/// occluded grid draws over the same 64 tiles. Ignored by default because it is a timing run.
#[test]
#[ignore = "throughput measurement; run with --ignored --nocapture"]
pub(super) fn persistent_hiz_overdraw_throughput() {
    use std::time::Instant;
    let prog = untested_program();
    let mut st = state(256, 256);
    st.depth = depth_state();
    let front = grid_quad(16, -0.8, [1.0, 0.0, 0.0, 1.0]); // window 0.1
    let back = grid_quad(16, 0.8, [0.0, 1.0, 0.0, 1.0]); // window 0.9
    let occluded = 32;
    let run = |raster: &mut Rasterizer, t: &mut RenderTarget, vm: &mut ShaderVm| {
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &NullSampler,
            &st,
            t,
            vm,
        );
        for _ in 0..occluded {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &back,
                &prog,
                &[],
                &NullSampler,
                &st,
                t,
                vm,
            );
        }
    };
    let time = |persistent: bool| -> (f64, usize) {
        let mut t = target(256, 256);
        let mut raster = Rasterizer::new();
        raster.set_persistent_hiz(persistent);
        let mut vm = ShaderVm::new();
        // One warm pass leaves the VM and scratch buffers initialized outside the timer.
        run(&mut raster, &mut t, &mut vm);
        t.clear_depth(1.0, true, None);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &front,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        let start = Instant::now();
        for _ in 0..occluded {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &back,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
        }
        (
            start.elapsed().as_secs_f64() * 1000.0,
            raster.hiz_tiles_skipped,
        )
    };
    let (baseline, base_skips) = time(false);
    let (persistent, skips) = time(true);
    println!(
        "256x256 {occluded} occluded grid draws over 64 tiles: baseline {baseline:.2} ms \
             ({base_skips} tile skips), persistent {persistent:.2} ms ({skips} tile skips), \
             speedup {:.2}x",
        baseline / persistent
    );
    assert_eq!(base_skips, 0, "the baseline must not skip whole tiles");
    assert!(skips > 0, "the persistent bound must skip whole tiles");
    assert!(
        persistent < baseline,
        "the persistent bound must not be slower"
    );
}
