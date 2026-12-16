// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Renders one `gl_FragDepth` draw with the SIMD flush or the forced scalar reference.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_frag_depth_draw(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    init_depth: f32,
    init_color: [f32; 4],
    force_scalar: bool,
) -> RenderTarget {
    let mut t = target(w, h);
    t.clear_color(init_color, [true; 4], None);
    t.clear_depth(init_depth, true, None);
    let mut raster = Rasterizer::new();
    raster.set_force_scalar_frag_depth(force_scalar);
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

pub(super) const VS_DEPTH_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute float a_depth;
varying float v_depth;
void main() { v_depth = a_depth; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) fn fs_frag_depth_varying() -> String {
    "#extension GL_EXT_frag_depth : enable\nprecision highp float;\n\
         varying float v_depth;\n\
         void main() { gl_FragDepthEXT = v_depth; gl_FragColor = vec4(0.25, 0.5, 0.75, 1.0); }"
        .to_string()
}

/// Uncached `gl_FragDepth` SIMD flush must match the scalar path for every tested
/// depth function, mask, non-finite/out-of-range depth, discard, and stencil case.
#[test]
pub(super) fn frag_depth_simd_matches_scalar_on_uncached_target() {
    let green = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
    let varying_prog = program(VS_DEPTH_VARY, &fs_frag_depth_varying());
    assert!(varying_prog.fs.reflection.writes_frag_depth);
    let depth_tri = |d: f32| {
        [
            varying(-1.0, -1.0, 0.0, 1.0, &[d]),
            varying(3.0, -1.0, 0.0, 1.0, &[d]),
            varying(-1.0, 3.0, 0.0, 1.0, &[d]),
        ]
    };
    let init_color = [0.25, 0.5, 0.75, 1.0];
    let mut st = state(8, 8);
    st.depth = DepthState {
        test_enabled: true,
        write_mask: true,
        func: CompareFunc::Less,
        ..DepthState::default()
    };
    let verts = fullscreen(0.6);
    let render = |prog: &CompiledProgram,
                  st: &DrawState,
                  verts: &[ClipVertex],
                  init_d: f32,
                  init_c: [f32; 4]| {
        let fast = render_frag_depth_draw(prog, st, verts, 8, 8, init_d, init_c, false);
        let slow = render_frag_depth_draw(prog, st, verts, 8, 8, init_d, init_c, true);
        assert_identical(&fast, &slow);
        fast
    };

    let fast = render(&green, &st, &verts, 0.9, init_color);
    assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
    assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.2).abs() < 1e-6);

    let fast = render(&green, &st, &verts, 0.1, init_color);
    assert_eq!(pixel(&fast, 4, 4), [64, 128, 191, 255]);
    assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.1).abs() < 1e-6);

    let mut lequal = st;
    lequal.depth.func = CompareFunc::Lequal;
    let fast = render(&green, &lequal, &verts, 0.2, init_color);
    assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
    let fast = render(&green, &st, &verts, 0.2, init_color);
    assert_eq!(pixel(&fast, 4, 4), [64, 128, 191, 255]);

    let mut no_write = st;
    no_write.depth.write_mask = false;
    let fast = render(&green, &no_write, &verts, 0.9, init_color);
    assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
    assert!((fast.depth.as_ref().unwrap()[4 * 8 + 4] - 0.9).abs() < 1e-6);

    let mut partial = st;
    partial.color_mask = [true, false, true, false];
    let fast = render(&green, &partial, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
    assert_eq!(pixel(&fast, 4, 4), [0, 102, 0, 204]);

    let mut forced = st;
    forced.force_opaque_alpha = true;
    let fast = render(&green, &forced, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
    assert_eq!(pixel(&fast, 4, 4)[3], 255);
    let mut forced_partial = forced;
    forced_partial.color_mask = [true, false, true, false];
    let fast = render(&green, &forced_partial, &verts, 0.9, [0.2, 0.4, 0.6, 0.8]);
    assert_eq!(pixel(&fast, 4, 4), [0, 102, 0, 255]);

    let nan = render(&varying_prog, &st, &depth_tri(f32::NAN), 0.9, init_color);
    assert!((nan.depth.as_ref().unwrap()[4 * 8 + 4] - 0.5).abs() < 1e-6);
    let high = render(&varying_prog, &st, &depth_tri(4.0), 0.9, init_color);
    assert_eq!(pixel(&high, 4, 4), [64, 128, 191, 255]);
    let low = render(&varying_prog, &st, &depth_tri(-2.0), 0.9, init_color);
    assert!((low.depth.as_ref().unwrap()[4 * 8 + 4]).abs() < 1e-6);

    const FS_DISCARD_DEPTH: &str = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
void main() {
    gl_FragDepthEXT = gl_FragCoord.x < 4.5 ? 0.1 : 0.9;
    if (gl_FragCoord.y < 3.0) discard;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
    let discard_prog = program(VS_BASIC, FS_DISCARD_DEPTH);
    let discard = render(&discard_prog, &st, &verts, 0.5, init_color);
    assert_eq!(pixel(&discard, 4, 0), [64, 128, 191, 255]);
    assert_eq!(pixel(&discard, 1, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&discard, 6, 4), [64, 128, 191, 255]);

    let face = StencilFace {
        func: CompareFunc::Always,
        ref_val: 0x33,
        write_mask: 0xFF,
        zpass: StencilOp::Replace,
        ..StencilFace::default()
    };
    let mut stencil_st = st;
    stencil_st.stencil = StencilState {
        enabled: true,
        front: face,
        back: face,
    };
    let fast = render(&green, &stencil_st, &verts, 0.9, init_color);
    assert_eq!(pixel(&fast, 4, 4), [0, 255, 0, 255]);
    assert_eq!(fast.stencil.as_ref().unwrap()[4 * 8 + 4], 0x33);
}

pub(super) fn cached_frag_depth_state(
    func: CompareFunc,
    write_mask: bool,
    color_mask: [bool; 4],
    force_opaque_alpha: bool,
) -> DrawState {
    let mut st = state(32, 32);
    st.depth = DepthState {
        test_enabled: true,
        write_mask,
        func,
        ..DepthState::default()
    };
    st.color_mask = color_mask;
    st.force_opaque_alpha = force_opaque_alpha;
    st
}

pub(super) fn cached_frag_depth_setup(batch: &mut Batch, cache: &mut TileCache) {
    batch.quads = 2;
    batch.qx[0] = 0;
    batch.qy[0] = 0;
    batch.qx[1] = 2;
    batch.qy[1] = 0;
    for (i, d) in cache.depth.iter_mut().enumerate() {
        *d = if i % 3 == 0 { 0.5 } else { 0.9 };
    }
    for (i, px) in cache.color.iter_mut().enumerate() {
        *px = [(i % 256) as u8, 0x40, 0x80, 0x20];
    }
    batch.depth[0] = Lane4::from_f32s(0.4, 0.6, 0.2, 0.95);
    batch.depth[1] = Lane4::from_f32s(0.3, 0.5, 0.7, 0.1);
    let slot = frag_out::DEPTH as usize;
    batch.outs[slot / 4][slot % 4].0[0] = Lane4::from_f32s(0.2, 0.9, f32::NAN, -2.0);
    batch.outs[slot / 4][slot % 4].0[1] = Lane4::from_f32s(4.0, f32::INFINITY, 0.25, 0.85);
    batch.outs[0][0].0[0] = Lane4::from_f32s(1.0, 0.5, 0.25, 0.75);
    batch.outs[0][1].0[0] = Lane4::from_f32s(0.0, 0.25, 0.5, 0.75);
    batch.outs[0][2].0[0] = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
    batch.outs[0][3].0[0] = Lane4::from_f32s(1.0, 0.5, 0.25, 0.0);
    batch.outs[0][0].0[1] = Lane4::from_f32s(0.9, 0.8, 0.7, 0.6);
    batch.outs[0][1].0[1] = Lane4::from_f32s(0.2, 0.3, 0.4, 0.5);
    batch.outs[0][2].0[1] = Lane4::from_f32s(0.6, 0.7, 0.8, 0.9);
    batch.outs[0][3].0[1] = Lane4::from_f32s(0.4, 0.3, 0.2, 0.1);
}

pub(super) type CachedFlushOut = (Vec<[u8; 4]>, Vec<f32>, Vec<u8>, u32, u32, u32);

pub(super) fn run_cached_frag_depth(
    st: &DrawState,
    force_scalar: bool,
    alive: u32,
) -> CachedFlushOut {
    let prog = red();
    let mut t = target(32, 32);
    let mut batch = Box::new(Batch::default());
    batch.reset(0);
    let mut cache = TileCache::default();
    cache.loaded_color = u32::MAX;
    cached_frag_depth_setup(&mut batch, &mut cache);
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
    {
        let mut ctx = Box::new(DrawCtx {
            program: &prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: st,
            clip: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            height: 32.0,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: true,
            has_stencil: st.stencil.enabled,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: true,
            has_pixel_test: true,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: st.force_opaque_alpha,
            line_batching: false,
            frag_depth: true,
            vrs_2x2: false,
        });
        let mut raster = Raster::new(
            &mut ctx,
            &[],
            &[],
            &mut batch,
            &mut t,
            Some(&mut cache),
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        raster.force_scalar_frag_depth = force_scalar;
        raster.flush_single_frag_depth(alive, true);
    }
    (
        cache.color.to_vec(),
        cache.depth.to_vec(),
        cache.stencil.to_vec(),
        cache.dirty_color,
        cache.dirty_depth,
        cache.dirty_stencil,
    )
}

/// The cached `gl_FragDepth` SIMD path must match the scalar tile-cache path,
/// including partial masks, depth writes, non-finite depths, and stencil fallback.
#[test]
pub(super) fn frag_depth_cached_simd_matches_scalar() {
    let cases = [
        (CompareFunc::Less, true, [true; 4], false, 0xFF),
        (CompareFunc::Lequal, true, [true; 4], false, 0x0F),
        (CompareFunc::Less, false, [true; 4], false, 0xFF),
        (
            CompareFunc::Less,
            true,
            [true, false, true, false],
            false,
            0xFF,
        ),
        (
            CompareFunc::Lequal,
            true,
            [false, false, false, false],
            true,
            0xFF,
        ),
        (
            CompareFunc::Less,
            true,
            [true, true, false, true],
            true,
            0x35,
        ),
    ];
    for (i, &(func, write_mask, color_mask, force_alpha, alive)) in cases.iter().enumerate() {
        let st = cached_frag_depth_state(func, write_mask, color_mask, force_alpha);
        let fast = run_cached_frag_depth(&st, false, alive);
        let slow = run_cached_frag_depth(&st, true, alive);
        assert_eq!(fast, slow, "cached frag depth case {i}");
    }

    let face = StencilFace {
        func: CompareFunc::Always,
        ref_val: 0x3C,
        write_mask: 0xFF,
        zpass: StencilOp::Replace,
        ..StencilFace::default()
    };
    let mut st = cached_frag_depth_state(CompareFunc::Less, true, [true; 4], false);
    st.stencil = StencilState {
        enabled: true,
        front: face,
        back: face,
    };
    let fast = run_cached_frag_depth(&st, false, 0xFF);
    let slow = run_cached_frag_depth(&st, true, 0xFF);
    assert_eq!(fast, slow, "stencil fallback must match scalar");
    assert_eq!(fast.2[0], 0x3C, "stencil zpass must still run");
    assert_eq!(
        fast.2[1], 0,
        "a failing depth lane must not write stencil zpass"
    );
    assert_eq!(fast.5 & 1, 1, "stencil row must be marked dirty");
}

/// Equal-depth prepass shading with `depthMask(false)` must match the generic path bit
/// for bit, and the balanced VRS packing must keep per-pixel depth and silhouette.
#[test]
pub(super) fn equal_depth_write_false_matches_generic_and_vrs() {
    let (w, h) = (64u32, 64u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let prog = alpha_program(false);
    let prepass_verts = translucent_quad(w, h, (0, 0, 64, 64), -0.5, [0.0, 0.0, 0.0, 1.0]);
    let mut prepass = state(w, h);
    prepass.depth = DepthState {
        test_enabled: true,
        write_mask: true,
        func: CompareFunc::Less,
        ..DepthState::default()
    };
    prepass.color_mask = [false; 4];
    let mut equal_verts = Vec::new();
    equal_verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (4, 4, 52, 48),
        -0.5,
        [0.8, 0.2, 0.1, 1.0],
    ));
    equal_verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (20, 10, 60, 58),
        -0.5,
        [0.1, 0.7, 0.3, 1.0],
    ));
    // A far quad must fail the EQUAL test everywhere.
    equal_verts.extend_from_slice(&translucent_quad(
        w,
        h,
        (0, 0, 64, 64),
        0.0,
        [0.9, 0.9, 0.9, 1.0],
    ));
    let mut equal = state(w, h);
    equal.depth = DepthState {
        test_enabled: true,
        write_mask: false,
        func: CompareFunc::Equal,
        ..DepthState::default()
    };

    let mut fast = target(w, h);
    fast.clear_color(clear, [true; 4], None);
    draw(
        PrimitiveMode::Triangles,
        &prepass_verts,
        &prog,
        &prepass,
        &mut fast,
    );
    draw(
        PrimitiveMode::Triangles,
        &equal_verts,
        &prog,
        &equal,
        &mut fast,
    );

    let mut reference = target(w, h);
    reference.clear_color(clear, [true; 4], None);
    draw(
        PrimitiveMode::Triangles,
        &prepass_verts,
        &prog,
        &prepass,
        &mut reference,
    );
    draw(
        PrimitiveMode::Triangles,
        &equal_verts,
        &prog,
        &generic_state(equal),
        &mut reference,
    );
    assert_identical(&fast, &reference);

    let mut vrs = target(w, h);
    vrs.clear_color(clear, [true; 4], None);
    draw(
        PrimitiveMode::Triangles,
        &prepass_verts,
        &prog,
        &prepass,
        &mut vrs,
    );
    let mut raster = Rasterizer::new();
    raster.set_vrs_2x2(true);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &equal_verts,
        &prog,
        &[],
        &NullSampler,
        &equal,
        &mut vrs,
        &mut vm,
    );
    assert!(
        raster.vrs_quads_pushed > 0,
        "Equal VRS must queue quad centres"
    );
    assert_vrs_parity(&fast, &vrs, 34.0);
}

/// Depth-only draws must skip shading and write the same depth as the generic path for
/// both a masked color target and a depth-only FBO, leaving color untouched.
#[test]
pub(super) fn depth_only_fast_path_matches_generic_and_leaves_color_untouched() {
    let (w, h) = (48u32, 40u32);
    let clear = [0.2, 0.3, 0.4, 1.0];
    let prog = alpha_program(false);
    let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);

    let mut masked = state(w, h);
    masked.depth = DepthState {
        test_enabled: true,
        write_mask: true,
        func: CompareFunc::Less,
        ..DepthState::default()
    };
    masked.color_mask = [false; 4];
    let mut fast = target(w, h);
    fast.clear_color(clear, [true; 4], None);
    let mut reference = target(w, h);
    reference.clear_color(clear, [true; 4], None);
    let mut untouched = target(w, h);
    untouched.clear_color(clear, [true; 4], None);
    draw(PrimitiveMode::Triangles, &verts, &prog, &masked, &mut fast);
    draw(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &generic_state(masked),
        &mut reference,
    );
    assert_identical(&fast, &reference);
    assert_eq!(fast.primary_rgba8(), untouched.primary_rgba8());
    assert!(fast.depth.as_ref().unwrap().iter().any(|z| *z < 1.0));

    let mut depth_only = state(w, h);
    depth_only.depth = DepthState {
        test_enabled: true,
        write_mask: true,
        func: CompareFunc::Lequal,
        ..DepthState::default()
    };
    let mut fast = RenderTarget::with_colors(w, h, &[], true, false).expect("depth target");
    let mut reference = RenderTarget::with_colors(w, h, &[], true, false).expect("depth target");
    draw(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &depth_only,
        &mut fast,
    );
    draw(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &generic_state(depth_only),
        &mut reference,
    );
    assert_identical(&fast, &reference);
    assert!(fast.depth.as_ref().unwrap().iter().any(|z| *z < 1.0));
}

/// The canvas blend families routed through the 4-wide cached SIMD path must stay
/// bit-identical to the scalar `blend_rgba` general path, including forced alpha.
#[test]
pub(super) fn simd_canvas_blend_modes_match_scalar_reference() {
    let (w, h) = (70u32, 50u32);
    let clear = [0.08, 0.08, 0.12, 1.0];
    let verts = blend_cases(w, h, [0.8, 0.1, 0.2, 0.5], [0.1, 0.6, 0.9, 0.4]);
    let prog = alpha_program(false);
    let modes = [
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
            ..BlendState::default()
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
            ..BlendState::default()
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
    for blend in modes {
        for force in [false, true] {
            let mut st = state(w, h);
            st.blend = blend;
            st.force_opaque_alpha = force;
            assert_ne!(blend_fast_kind(&st, true, 1, true), BlendFastKind::None);
            let fast = render_blended(&prog, &st, &verts, w, h, clear);
            let reference = render_blended(&prog, &generic_state(st), &verts, w, h, clear);
            assert_pixels_close(&fast, &reference, 0);
            assert_eq!(fast.depth, reference.depth);
        }
    }
}

/// Deferred spotlight volume shape: `GREATER`, `depthMask(false)`, additive blend, and
/// `discard` on half the pixels. The read-only early-Z path must reject depth-failing
/// quads before shading, keep discarded lanes out of the blend, and match the generic
/// path bit for bit. Writing depth with `GREATER` must stay on the generic path.
#[test]
pub(super) fn deferred_spotlights_greater_discard_blend_matches_generic() {
    const FS_DISCARD_X: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (gl_FragCoord.x < 20.0) discard;
    gl_FragColor = vec4(abs(v_color.rgb), v_color.a);
}
"#;
    let (w, h) = (40u32, 40u32);
    let clear = [0.05, 0.15, 0.25, 1.0];
    let prog = program(VS_VARY, FS_DISCARD_X);
    assert!(prog.fs.reflection.uses_discard);
    assert_ne!(prog.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
    assert!(prog.fs.reflection.trivial.is_none());
    let quad = |rect: (i32, i32, i32, i32), z_top: f32, z_bot: f32, rgb: [f32; 3]| {
        let (x0, y0, x1, y1) = rect;
        let corner = |px: i32, py: i32, z: f32, a: f32| {
            varying(
                clip_x(px, w),
                clip_y(py, h),
                z,
                1.0,
                &[rgb[0], rgb[1], rgb[2], a],
            )
        };
        [
            corner(x0, y0, z_top, 0.1),
            corner(x1, y0, z_top, 0.9),
            corner(x1, y1, z_bot, 0.9),
            corner(x0, y0, z_top, 0.1),
            corner(x1, y1, z_bot, 0.9),
            corner(x0, y1, z_bot, 0.1),
        ]
    };
    let mut verts = Vec::new();
    verts.extend_from_slice(&quad((4, 4, 36, 30), -0.2, 0.4, [0.8, 0.1, 0.2]));
    verts.extend_from_slice(&quad((10, 8, 38, 36), 0.0, 0.5, [0.1, 0.6, 0.9]));
    let mut st = state(w, h);
    st.depth = DepthState {
        test_enabled: true,
        write_mask: false,
        func: CompareFunc::Greater,
        ..DepthState::default()
    };
    st.blend = one_one_blend();
    assert_eq!(blend_fast_kind(&st, true, 1, true), BlendFastKind::OneOne);
    let run = |prog: &CompiledProgram, st: &DrawState| -> (RenderTarget, usize) {
        let mut t = target(w, h);
        t.clear_color(clear, [true; 4], None);
        t.clear_depth(0.5, true, None);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        (t, raster.read_only_zless_quads)
    };
    let (fast, quads) = run(&prog, &st);
    assert!(
        quads > 0,
        "GREATER discard blend must use the read-only early-Z path"
    );
    let (reference, generic_quads) = run(&prog, &generic_state(st));
    assert_eq!(generic_quads, 0, "generic path must not take the fast path");
    assert_identical(&fast, &reference);

    // Negative control: GREATER with depth writes cannot early-Z before the shader.
    let mut writing = st;
    writing.depth.write_mask = true;
    assert_eq!(
        blend_fast_kind(&writing, true, 1, true),
        BlendFastKind::None
    );
    let (neg, neg_quads) = run(&prog, &writing);
    assert_eq!(neg_quads, 0);
    assert_identical(&neg, &run(&prog, &generic_state(writing)).0);

    let plain = alpha_program(false);
    let (plain_fast, plain_quads) = run(&plain, &writing);
    assert_eq!(
        plain_quads, 0,
        "non-discard GREATER write must stay generic"
    );
    assert_identical(&plain_fast, &run(&plain, &generic_state(writing)).0);
}

/// Read-only `EQUAL`/`GREATER`/`GEQUAL` with `discard` and `depthMask(false)` must take
/// the fine-quad early-Z path for opaque and additive-blend draws, leave depth untouched,
/// and match the generic path; the same funcs with depth writes must stay generic.
#[test]
pub(super) fn read_only_depth_discard_opaque_and_blend_match_generic() {
    let (w, h) = (32u32, 32u32);
    let clear = [0.1, 0.2, 0.3, 1.0];
    let prog = alpha_program(true);
    assert!(prog.fs.reflection.uses_discard);
    for func in [
        CompareFunc::Equal,
        CompareFunc::Greater,
        CompareFunc::Gequal,
    ] {
        let z_bot = if func == CompareFunc::Equal { 0.0 } else { 0.4 };
        let rgb = [0.8, 0.3, 0.2];
        let corner = |px: i32, py: i32, z: f32, a: f32| {
            varying(
                clip_x(px, w),
                clip_y(py, h),
                z,
                1.0,
                &[rgb[0], rgb[1], rgb[2], a],
            )
        };
        let verts = [
            corner(4, 4, 0.0, 0.1),
            corner(28, 4, 0.0, 0.9),
            corner(28, 28, z_bot, 0.9),
            corner(4, 4, 0.0, 0.1),
            corner(28, 28, z_bot, 0.9),
            corner(4, 28, z_bot, 0.1),
        ];
        for blend in [false, true] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: true,
                write_mask: false,
                func,
                ..DepthState::default()
            };
            if blend {
                st.blend = one_one_blend();
            }
            let run = |st: &DrawState| -> (RenderTarget, usize) {
                let mut t = target(w, h);
                t.clear_color(clear, [true; 4], None);
                t.clear_depth(0.5, true, None);
                let mut raster = Rasterizer::new();
                let mut vm = ShaderVm::new();
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    st,
                    &mut t,
                    &mut vm,
                );
                (t, raster.read_only_zless_quads)
            };
            let (fast, quads) = run(&st);
            assert!(
                quads > 0,
                "func {func:?} blend {blend} must use the read-only early-Z path"
            );
            let (reference, ref_quads) = run(&generic_state(st));
            assert_eq!(ref_quads, 0);
            assert_identical(&fast, &reference);

            let mut writing = st;
            writing.depth.write_mask = true;
            let (neg, neg_quads) = run(&writing);
            assert_eq!(
                neg_quads, 0,
                "func {func:?} blend {blend} with depth writes must stay generic"
            );
            assert_identical(&neg, &run(&generic_state(writing)).0);
        }
    }
}
