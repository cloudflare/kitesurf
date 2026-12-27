// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Sampler that echoes the interpolated UV back as RGBA so a test can read the mapping.
pub(super) struct UvSampler;

impl TextureSampler for UvSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        [u, v, Lane4::zero(), Lane4::splat_f32(1.0)]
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

#[test]
pub(super) fn sampled_opaque_affine_uv_maps_linearly() {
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
    let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
    let corner = |x: f32, y: f32, u: f32, v: f32| varying(x, y, 0.0, 1.0, &[u, v]);
    let verts = [
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, -1.0, 1.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, -1.0, 0.0, 1.0),
        corner(1.0, 1.0, 1.0, 0.0),
        corner(-1.0, 1.0, 0.0, 0.0),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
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
    for y in 0..8usize {
        for x in 0..8usize {
            let u = (x as f32 + 0.5) / 8.0;
            let v = (y as f32 + 0.5) / 8.0;
            let want = [pack_u8(u), pack_u8(v), 0, 255];
            let got = pixel(&t, x, y);
            assert!(
                got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                "pixel ({x}, {y}) = {got:?}, want {want:?}"
            );
        }
    }
}

#[test]
pub(super) fn varying_order_follows_swapped_winding() {
    // One CCW triangle: a=(-1,-1) red, b=(1,-1) green, c=(0,1) blue.
    // In top-down screen space its signed area is negative, so `push` swaps b/c;
    // the varyings must swap with them or the colors permute.
    let fs = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
    let prog = program(VS_VARY, fs);
    let st = state(8, 8);
    let mut t = target(8, 8);
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(0.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    let near_a = pixel(&t, 0, 7);
    assert!(
        near_a[0] > 200 && near_a[1] < 64 && near_a[2] < 64,
        "near a = {near_a:?}"
    );
    let near_b = pixel(&t, 7, 7);
    assert!(
        near_b[1] > 200 && near_b[0] < 64 && near_b[2] < 64,
        "near b = {near_b:?}"
    );
    let near_c = pixel(&t, 4, 1);
    assert!(
        near_c[2] > 180 && near_c[0] < 64 && near_c[1] < 80,
        "near c = {near_c:?}"
    );
}

#[test]
pub(super) fn discard_depth_test_writes_only_surviving_pixels() {
    // The first draw fills every pixel at z=0.75; the second discards x < 8 and must
    // leave both color and depth untouched for those lanes while it overwrites the rest.
    const FS: &str = r#"
precision highp float;
void main() {
  if (gl_FragCoord.x < 8.0) discard;
  gl_FragColor = vec4(0.0, 0.0, 1.0, 1.0);
}
"#;
    let fill = program(VS_BASIC, &fs_const([1.0, 0.0, 0.0, 1.0]));
    let discarding = program(VS_BASIC, FS);
    let mut t = target(16, 16);
    let mut st = state(16, 16);
    st.depth.test_enabled = true;
    let quad = |z: f32| {
        [
            vertex(-1.0, -1.0, z, 1.0),
            vertex(1.0, -1.0, z, 1.0),
            vertex(1.0, 1.0, z, 1.0),
            vertex(-1.0, -1.0, z, 1.0),
            vertex(1.0, 1.0, z, 1.0),
            vertex(-1.0, 1.0, z, 1.0),
        ]
    };
    draw(PrimitiveMode::Triangles, &quad(0.5), &fill, &st, &mut t);
    draw(
        PrimitiveMode::Triangles,
        &quad(0.25),
        &discarding,
        &st,
        &mut t,
    );
    let depth = t.depth.as_ref().expect("depth attachment");
    for y in 0..16usize {
        for x in 0..16usize {
            let want = if x < 8 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            assert_eq!(pixel(&t, x, y), want, "pixel ({x}, {y})");
            let z = if x < 8 { 0.75 } else { 0.625 };
            assert!((depth[y * 16 + x] - z).abs() < 1e-6, "depth ({x}, {y})");
        }
    }
}

/// A cutout draw takes the early-Z tile path: discarded lanes must write neither
/// color nor depth, surviving lanes must write both, and the output must match the
/// generic path even when two cutout triangles overlap inside one tile.
#[test]
pub(super) fn discard_zless_respects_early_z_and_matches_generic() {
    const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.5) discard;
    gl_FragColor = vec4(abs(v_color.rgb), 1.0);
}
"#;
    let (w, h) = (16u32, 16u32);
    let cutout = program(VS_VARY, FS);
    let fill = untested_program();
    let r = &cutout.fs.reflection;
    assert!(r.uses_discard && r.trivial.is_none() && r.color_output_count == 1);
    let mut st = state(w, h);
    st.depth = depth_state();
    assert!(opaque_discard_draw(
        &st,
        true,
        1,
        r.uses_discard,
        r.trivial,
        true
    ));
    assert!(!opaque_discard_draw(
        &generic_state(st),
        true,
        1,
        r.uses_discard,
        r.trivial,
        true
    ));

    // Alpha ramps left-to-right across a fullscreen quad, so x < 8 discards.
    let quad = |z: f32, left: [f32; 4], right: [f32; 4]| {
        [
            varying(-1.0, -1.0, z, 1.0, &left),
            varying(1.0, -1.0, z, 1.0, &right),
            varying(1.0, 1.0, z, 1.0, &right),
            varying(-1.0, -1.0, z, 1.0, &left),
            varying(1.0, 1.0, z, 1.0, &right),
            varying(-1.0, 1.0, z, 1.0, &left),
        ]
    };
    let mut cutouts = Vec::new();
    // Window z 0.25 on the right only; the left half discards.
    cutouts.extend_from_slice(&quad(-0.5, [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 1.0, 1.0]));
    // Window z 0.4 on the left only, overlapping the first quad's tile.
    cutouts.extend_from_slice(&quad(-0.2, [0.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 0.0]));
    let render = |st: &DrawState| {
        let mut t = target(w, h);
        let green = [0.0, 1.0, 0.0, 1.0];
        draw(
            PrimitiveMode::Triangles,
            &quad(0.0, green, green),
            &fill,
            st,
            &mut t,
        );
        draw(PrimitiveMode::Triangles, &cutouts, &cutout, st, &mut t);
        // Nearer than the background but farther than the surviving cutout lane.
        let yellow = [1.0, 1.0, 0.0, 1.0];
        draw(
            PrimitiveMode::Triangles,
            &quad(-0.25, yellow, yellow),
            &fill,
            st,
            &mut t,
        );
        t
    };
    let fast = render(&st);
    let generic = render(&generic_state(st));
    assert_identical(&fast, &generic);
    for x in 0..8usize {
        assert_eq!(pixel(&fast, x, 8), [255, 255, 0, 255], "left pixel ({x})");
    }
    for x in 8..16usize {
        assert_eq!(pixel(&fast, x, 8), [0, 0, 255, 255], "right pixel ({x})");
    }
    let depth = fast.depth.as_ref().expect("depth attachment");
    for x in 0..8usize {
        assert!((depth[8 * 16 + x] - 0.375).abs() < 1e-6, "left depth ({x})");
    }
    for x in 8..16usize {
        assert!((depth[8 * 16 + x] - 0.25).abs() < 1e-6, "right depth ({x})");
    }

    // `LEQUAL` (the three.js default) shares the same early-Z cutout path.
    let mut lequal = st;
    lequal.depth.func = CompareFunc::Lequal;
    assert!(opaque_discard_draw(
        &lequal,
        true,
        1,
        r.uses_discard,
        r.trivial,
        true
    ));
    let fast = render(&lequal);
    assert_identical(&fast, &render(&generic_state(lequal)));
}

pub(super) const VS_UNTESTED: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const FS_UNTESTED: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb, 1.0); }
"#;

pub(super) fn untested_program() -> CompiledProgram {
    let prog = program(VS_UNTESTED, FS_UNTESTED);
    assert!(
        prog.fs.reflection.trivial.is_none(),
        "shader must use the VM path"
    );
    prog
}

pub(super) fn colored_quad(color: [f32; 4]) -> [ClipVertex; 6] {
    [
        varying(-1.0, -1.0, 0.0, 1.0, &color),
        varying(1.0, -1.0, 0.0, 1.0, &color),
        varying(1.0, 1.0, 0.0, 1.0, &color),
        varying(-1.0, -1.0, 0.0, 1.0, &color),
        varying(1.0, 1.0, 0.0, 1.0, &color),
        varying(-1.0, 1.0, 0.0, 1.0, &color),
    ]
}

/// A no-op stencil test forces the generic tile loop without changing any pixel.
pub(super) fn generic_state(mut st: DrawState) -> DrawState {
    st.stencil = StencilState {
        enabled: true,
        front: StencilFace::default(),
        back: StencilFace::default(),
    };
    st
}

pub(super) fn render_untested(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
) -> RenderTarget {
    let mut t = target(w, h);
    draw(PrimitiveMode::Triangles, verts, prog, st, &mut t);
    t
}

pub(super) fn assert_identical(a: &RenderTarget, b: &RenderTarget) {
    assert_eq!(a.width, b.width);
    assert_eq!(a.height, b.height);
    assert_eq!(a.primary_rgba8(), b.primary_rgba8());
    assert_eq!(a.depth.as_deref(), b.depth.as_deref());
    assert_eq!(a.stencil.as_deref(), b.stencil.as_deref());
}

#[test]
pub(super) fn opaque_untested_matches_generic_on_a_70x50_quad() {
    let prog = untested_program();
    let st = state(70, 50);
    assert!(opaque_untested_draw(
        &st,
        true,
        1,
        false,
        prog.fs.reflection.trivial
    ));
    assert!(!opaque_untested_draw(
        &generic_state(st),
        true,
        1,
        false,
        prog.fs.reflection.trivial
    ));
    let verts = colored_quad([0.25, 0.5, 0.75, 1.0]);
    let fast = render_untested(&prog, &st, &verts, 70, 50);
    let generic = render_untested(&prog, &generic_state(st), &verts, 70, 50);
    assert_identical(&fast, &generic);
    // DepthMask stays true by default, but no depth test means no depth or stencil write.
    assert!(fast
        .depth
        .as_ref()
        .is_some_and(|d| d.iter().all(|&z| z == 1.0)));
    assert!(fast
        .stencil
        .as_ref()
        .is_some_and(|s| s.iter().all(|&v| v == 0)));
    // The two-triangle quad shades every pixel exactly once.
    for y in 0..50usize {
        for x in 0..70usize {
            let got = pixel(&fast, x, y);
            assert!(
                got.iter()
                    .zip([64, 128, 191, 255])
                    .all(|(a, b)| a.abs_diff(b) <= 1),
                "pixel ({x}, {y}) = {got:?}"
            );
        }
    }
}

#[test]
pub(super) fn opaque_untested_full_tile_matches_generic() {
    let prog = untested_program();
    let st = state(96, 96);
    assert!(opaque_untested_draw(
        &st,
        true,
        1,
        false,
        prog.fs.reflection.trivial
    ));
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(3.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(-1.0, 3.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(96, 96);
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
        w: 96,
        h: 96,
    };
    for ty in 0..3 {
        for tx in 0..3 {
            let tile = Rect {
                x: tx * 32,
                y: ty * 32,
                w: 32,
                h: 32,
            };
            assert!(
                tri_covers_tile(&raster.tris[0], tile, clip, 96, 96),
                "tile ({tx}, {ty}) must take the full-tile shortcut"
            );
        }
    }
    let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
    assert_identical(&fast, &generic);
    assert_eq!(pixel(&fast, 48, 48), [255, 0, 0, 255]);
}

/// The full-tile strip path precomputes `1 / gl_FragCoord.w` when all vertices share it;
/// a per-vertex color ramp must stay bit-identical to the per-quad perspective divide.
#[test]
pub(super) fn opaque_untested_full_tile_const_w_matches_generic() {
    let prog = untested_program();
    let st = state(96, 96);
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(3.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(-1.0, 3.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let fast = render_untested(&prog, &st, &verts, 96, 96);
    let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
    assert_identical(&fast, &generic);
    assert_ne!(pixel(&fast, 8, 8), pixel(&fast, 88, 8));
}

/// Covered affine fast path with `gl_FragCoord`, per-vertex varyings, a varying depth,
/// and a 70x50 target whose edge tiles are only partly inside the viewport. The generic
/// stencil-forced path is the per-pixel reference.
#[test]
pub(super) fn opaque_untested_covered_affine_matches_generic_with_builtins_and_partial_tiles() {
    const FS_COORD_VARY: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    vec3 c = v_color.rgb + vec3(gl_FragCoord.x, gl_FragCoord.y, gl_FragCoord.z) * 0.01;
    gl_FragColor = vec4(fract(c), gl_FragCoord.w);
}
"#;
    let prog = program(VS_UNTESTED, FS_COORD_VARY);
    assert!(
        prog.fs.reflection.trivial.is_none(),
        "shader must use the VM path"
    );
    assert_ne!(prog.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
    let mut st = state(70, 50);
    // Odd viewport origin makes the tile grid unaligned to quads and leaves a partial
    // bottom row, exercising box-edge and leftover quads in the covered path.
    st.viewport = Rect {
        x: 1,
        y: 1,
        w: 69,
        h: 49,
    };
    assert!(opaque_untested_draw(
        &st,
        true,
        1,
        false,
        prog.fs.reflection.trivial
    ));
    let verts = [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.2, 0.1, 0.5]),
        varying(3.0, -1.0, 0.5, 1.0, &[0.1, 0.9, 0.3, 0.75]),
        varying(-1.0, 3.0, 0.0, 1.0, &[0.2, 0.3, 0.8, 0.25]),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(70, 50);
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
    let generic = render_untested(&prog, &generic_state(st), &verts, 70, 50);
    assert_identical(&fast, &generic);
    // Full tiles satisfy `tri_covers_tile`, while the partial 5x17 corner box is
    // covered by `box_interior` and still takes the covered fast path.
    assert_eq!(raster.tris.len(), 1);
    let tri = &raster.tris[0];
    let clip = Rect {
        x: 1,
        y: 0,
        w: 69,
        h: 49,
    };
    assert!(tri_covers_tile(
        tri,
        Rect {
            x: 1,
            y: 0,
            w: 32,
            h: 32
        },
        clip,
        70,
        50
    ));
    assert!(!tri_covers_tile(
        tri,
        Rect {
            x: 65,
            y: 32,
            w: 32,
            h: 32
        },
        clip,
        70,
        50
    ));
    assert!(box_interior(tri, 65, 32, 70, 49));
    assert!(tri_const_inv_inv_w(tri.inv_w).is_some());
}

/// Negative control for the covered fast path: a diagonal triangle covers only part of
/// its clipped box, so it keeps the generic per-quad coverage loop and stays identical.
#[test]
pub(super) fn opaque_untested_uncovered_affine_keeps_generic_coverage() {
    let prog = untested_program();
    let st = state(64, 64);
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, -1.0, 0.0, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(-1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut fast = target(64, 64);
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
    assert!(!box_interior(&raster.tris[0], 0, 0, 64, 64));
    let generic = render_untested(&prog, &generic_state(st), &verts, 64, 64);
    assert_identical(&fast, &generic);
}

/// Overlapping translucent covered quads keep draw order and the fast-blend formula
/// bit-identical to the generic path, including on partial viewport edge tiles.
#[test]
pub(super) fn blend_fast_overlapping_covered_affine_quads_match_generic() {
    let prog = alpha_program(false);
    let w = 70u32;
    let h = 50u32;
    let mut verts = Vec::new();
    verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (0, 0, 70, 50),
        0.0,
        [0.9, 0.2, 0.1, 0.6],
    ));
    verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (20, 10, 70, 50),
        0.0,
        [0.1, 0.8, 0.2, 0.5],
    ));
    verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (4, 2, 66, 48),
        0.0,
        [0.2, 0.3, 0.9, 0.7],
    ));
    let mut st = state(w, h);
    st.blend = src_alpha_blend(false);
    assert!(matches!(
        blend_fast_kind(&st, true, 1, true),
        BlendFastKind::SrcAlpha { .. }
    ));
    let clear = [0.05, 0.15, 0.25, 1.0];
    let fast = render_blended(&prog, &st, &verts, w, h, clear);
    let generic = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
    assert_identical(&fast, &generic);
}

/// Two triangles whose quads overlap inside one tile: the far triangle must flush the
/// near triangle's queued quads before its depth test, or it overwrites the nearer color.
#[test]
pub(super) fn multi_tri_flushes_overlapping_quads_between_triangles() {
    let prog = untested_program();
    let near = [1.0, 0.0, 0.0, 1.0];
    let far = [0.0, 0.0, 1.0, 1.0];
    let corner = |x: f32, y: f32, z: f32, color: [f32; 4]| varying(x, y, z, 1.0, &color);
    // A 2x2 pixel quad is one batch quad; both of its triangles cover the same pixels.
    let mut verts = Vec::new();
    for z in [-0.5f32, 0.0] {
        let color = if z < -0.25 { near } else { far };
        verts.extend_from_slice(&[
            corner(-1.0, 1.0, z, color),
            corner(-0.5, 1.0, z, color),
            corner(-0.5, 0.5, z, color),
            corner(-1.0, 1.0, z, color),
            corner(-0.5, 0.5, z, color),
            corner(-1.0, 0.5, z, color),
        ]);
    }
    // A no-op stencil forces the generic quad path; the plain state takes the early-Z path.
    let mut zless = state(8, 8);
    zless.depth = depth_state();
    let mut generic = generic_state(zless);
    generic.depth = depth_state();
    let fast = render_untested(&prog, &zless, &verts, 8, 8);
    let reference = render_untested(&prog, &generic, &verts, 8, 8);
    assert_identical(&fast, &reference);
    // The near quad leaves one queued quad behind when its second triangle starts, so the
    // far triangle must flush it before its own depth test reads the cache.
    assert_eq!(pixel(&fast, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&fast, 1, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(&fast, 2, 0), [0, 0, 0, 0]);
    assert_eq!(pixel(&fast, 0, 2), [0, 0, 0, 0]);
    let depth = fast.depth.as_ref().expect("depth attachment");
    assert_eq!(depth[0], 0.25);
    assert_eq!(depth[2], 1.0);
}

#[test]
pub(super) fn opaque_untested_preserves_painter_order() {
    let prog = untested_program();
    let st = state(64, 64);
    let mut verts = Vec::new();
    verts.extend_from_slice(&colored_quad([1.0, 0.0, 0.0, 1.0]));
    // Right-half quad, drawn second, must win every overlap.
    verts.extend_from_slice(&[
        varying(0.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(1.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(0.0, -1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(1.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
        varying(0.0, 1.0, 0.0, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ]);
    let fast = render_untested(&prog, &st, &verts, 64, 64);
    let generic = render_untested(&prog, &generic_state(st), &verts, 64, 64);
    assert_identical(&fast, &generic);
    assert_eq!(pixel(&fast, 16, 32), [255, 0, 0, 255]);
    assert_eq!(pixel(&fast, 48, 32), [0, 0, 255, 255]);
}

#[test]
pub(super) fn opaque_untested_never_bypasses_scissor() {
    let prog = untested_program();
    let mut st = state(96, 96);
    st.scissor = Some(Rect {
        x: 40,
        y: 40,
        w: 20,
        h: 20,
    });
    let verts = [
        varying(-1.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(3.0, -1.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(-1.0, 3.0, 0.0, 1.0, &[1.0, 0.0, 0.0, 1.0]),
    ];
    let fast = render_untested(&prog, &st, &verts, 96, 96);
    let generic = render_untested(&prog, &generic_state(st), &verts, 96, 96);
    assert_identical(&fast, &generic);
    // Top-down scissor is x 40..60, y 36..56; the 32x32 tile must not escape it.
    assert_eq!(pixel(&fast, 45, 40), [255, 0, 0, 255]);
    assert_eq!(pixel(&fast, 59, 55), [255, 0, 0, 255]);
    assert_eq!(pixel(&fast, 65, 40), [0, 0, 0, 0]);
    assert_eq!(pixel(&fast, 40, 30), [0, 0, 0, 0]);
    assert_eq!(pixel(&fast, 30, 40), [0, 0, 0, 0]);
}
