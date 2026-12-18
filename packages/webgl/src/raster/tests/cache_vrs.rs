// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
pub(super) fn fully_occluded_draw_stores_no_rows() {
    let prog = untested_program();
    let mut st = state(32, 32);
    st.depth = depth_state();
    let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
    for v in &mut near {
        v.clip[2] = -0.5;
    }
    let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
    for v in &mut far {
        v.clip[2] = 0.5;
    }

    let mut t = target(32, 32);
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
        "the first draw must store its rows"
    );
    let color = t.primary_rgba8().unwrap().to_vec();
    let depth = t.depth.clone().unwrap();
    let stencil = t.stencil.clone().unwrap();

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
        "a fully occluded draw stored rows"
    );
    assert_eq!(raster.cache.dirty_color, 0);
    assert_eq!(raster.cache.dirty_depth, 0);
    assert_eq!(raster.cache.dirty_stencil, 0);
    assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
    assert_eq!(t.depth.as_ref().unwrap(), &depth);
    assert_eq!(t.stencil.as_ref().unwrap(), &stencil);

    let (reference, _) = render_sequence(
        32,
        32,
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
pub(super) fn clean_tile_load_matches_untiled_after_clear() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = colored_quad([0.25, 0.5, 0.75, 1.0]);
    let setup = |t: &mut RenderTarget| {
        t.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        t.clear_depth(0.75, true, None);
    };
    let mut probe = target(64, 64);
    setup(&mut probe);
    assert!(probe.is_color0_tile_clean(0, 0));
    assert!(probe.is_depth_tile_clean(0, 0));
    assert_eq!(probe.clear_color0_val(), [51, 102, 153, 255]);
    assert_eq!(probe.clear_depth_val(), 0.75);

    let (tiled, rows) = assert_tiled_matches_untiled(
        64,
        64,
        setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert!(rows > 0, "the draw must store the rows it wrote");
    // Storing a tile must drop its clean bit, so a later draw cannot fill it back.
    assert!(!tiled.is_color0_tile_clean(0, 0));
    assert!(!tiled.is_depth_tile_clean(0, 0));
    assert_eq!(pixel(&tiled, 10, 10), [64, 128, 191, 255]);
}

#[test]
pub(super) fn clean_tile_load_matches_untiled_for_alpha_blend() {
    let prog = varying_program();
    let mut st = state(64, 64);
    st.blend = blend_src_alpha();
    let verts = colored_quad([0.0, 0.0, 1.0, 0.5]);
    let setup = |t: &mut RenderTarget| {
        t.clear_color_attachment(0, [0.5, 0.25, 0.0, 1.0], [true; 4], None);
    };
    let (tiled, rows) = assert_tiled_matches_untiled(
        64,
        64,
        setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert!(rows > 0);
    assert!(!tiled.is_color0_tile_clean(0, 0));
    // Blue over orange: every pixel is the blended destination, not the clear color.
    assert_eq!(pixel(&tiled, 5, 5), [64, 32, 128, 255]);
}

#[test]
pub(super) fn partial_scissor_clear_invalidates_clean_tiles() {
    let mut t = target(64, 64);
    assert!(t.is_color0_tile_clean(0, 0));
    t.clear_color_attachment(
        0,
        [1.0, 0.0, 0.0, 1.0],
        [true; 4],
        Some(Rect {
            x: 0,
            y: 0,
            w: 16,
            h: 16,
        }),
    );
    assert!(
        !t.is_color0_tile_clean(0, 0),
        "a scissored clear is not a whole-tile value"
    );
    t.clear_color_attachment(0, [0.0, 1.0, 0.0, 1.0], [true; 4], None);
    assert!(t.is_color0_tile_clean(0, 0));
    assert_eq!(t.clear_color0_val(), [0, 255, 0, 255]);

    let prog = varying_program();
    let mut st = state(64, 64);
    st.blend = blend_src_alpha();
    let verts = colored_quad([0.0, 0.0, 1.0, 0.5]);
    let setup = |t: &mut RenderTarget| {
        t.clear_color_attachment(
            0,
            [1.0, 0.0, 0.0, 1.0],
            [true; 4],
            Some(Rect {
                x: 0,
                y: 0,
                w: 16,
                h: 16,
            }),
        );
    };
    let (tiled, _) = assert_tiled_matches_untiled(
        64,
        64,
        setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert_eq!(pixel(&tiled, 5, 60), [128, 0, 128, 255]);
}

#[test]
pub(super) fn stencil_zfail_marks_stencil_rows_dirty() {
    let prog = untested_program();
    let face = StencilFace {
        func: CompareFunc::Always,
        ref_val: 0xAB,
        zfail: StencilOp::Replace,
        ..StencilFace::default()
    };
    let mut st = state(32, 32);
    st.depth = depth_state();
    st.stencil = StencilState {
        enabled: true,
        front: face,
        back: face,
    };
    let verts = colored_quad([1.0, 0.0, 0.0, 1.0]);
    let setup = |t: &mut RenderTarget| {
        t.clear_depth(0.1, true, None);
        t.clear_stencil(0, 0xFF, None);
    };
    let mut t = target(32, 32);
    setup(&mut t);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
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
    // The triangle at depth 0.5 fails LESS, so only the zfail stencil write lands.
    assert_ne!(
        raster.cache.dirty_stencil, 0,
        "a zfail write must mark the stencil row"
    );
    assert_eq!(
        raster.cache.dirty_color, 0,
        "a rejected pixel writes no color"
    );
    assert!(
        raster.store_rows_written > 0,
        "the stencil row must be stored"
    );
    assert_eq!(t.stencil.as_ref().unwrap()[0], 0xAB);
    assert!(t.primary_rgba8().unwrap().iter().all(|&b| b == 0));

    let (reference, _) = render_sequence(
        32,
        32,
        true,
        setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&t, &reference);
}

#[test]
pub(super) fn untiled_points_invalidate_clean_before_a_tiled_draw() {
    let prog = varying_program();
    let mut point = vertex(0.0, 0.0, 0.0, 1.0);
    point.point_size = 4.0;
    point.varyings[..4].copy_from_slice(&[0.0, 1.0, 0.0, 1.0]);
    let points = [point];
    let tri = colored_quad([0.0, 0.0, 1.0, 0.5]);
    let mut st = state(32, 32);
    st.blend = blend_src_alpha();
    let setup = |t: &mut RenderTarget| {
        t.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
    };

    let mut t = target(32, 32);
    setup(&mut t);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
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
        !t.is_color0_tile_clean(0, 0),
        "an untiled point draw must invalidate the bit"
    );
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

    let (reference, _) = render_sequence(
        32,
        32,
        true,
        setup,
        &[
            TestDraw {
                mode: PrimitiveMode::Points,
                verts: &points,
                prog: &prog,
                state: &st,
            },
            TestDraw {
                mode: PrimitiveMode::Triangles,
                verts: &tri,
                prog: &prog,
                state: &st,
            },
        ],
    );
    assert_identical(&t, &reference);
    // The blend must see the green point pixel as its destination, not the clear black.
    let center = pixel(&t, 15, 15);
    assert_eq!(
        center,
        [0, 128, 128, 255],
        "point pixel did not reach the blend"
    );
}

/// Smooth, non-trivial fragment shader: a quad-centre sample is accurate but not exact.
pub(super) const FS_SMOOTH: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(v_color.rgb * v_color.rgb, 1.0); }
"#;

pub(super) fn render_with_vrs(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    vrs: bool,
) -> RenderTarget {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    raster.set_vrs_2x2(vrs);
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

/// Mean absolute RGB-channel error over covered pixels, in 0..=255 units.
pub(super) fn covered_mae(a: &RenderTarget, b: &RenderTarget) -> f64 {
    let (pa, pb) = (a.primary_rgba8().unwrap(), b.primary_rgba8().unwrap());
    let (mut sum, mut count) = (0u64, 0u64);
    for (ca, cb) in pa.chunks_exact(4).zip(pb.chunks_exact(4)) {
        if ca[3] == 0 {
            continue;
        }
        for c in 0..3 {
            sum += u64::from(ca[c].abs_diff(cb[c]));
        }
        count += 3;
    }
    if count == 0 {
        0.0
    } else {
        sum as f64 / count as f64
    }
}

/// PSNR over the RGB channels, in dB; infinite for a bit-identical pair.
pub(super) fn psnr(a: &RenderTarget, b: &RenderTarget) -> f64 {
    let (pa, pb) = (a.primary_rgba8().unwrap(), b.primary_rgba8().unwrap());
    let (mut se, mut n) = (0.0f64, 0u64);
    for (ca, cb) in pa.chunks_exact(4).zip(pb.chunks_exact(4)) {
        for c in 0..3 {
            let d = f64::from(ca[c]) - f64::from(cb[c]);
            se += d * d;
            n += 1;
        }
    }
    if se == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (255.0f64 * 255.0 / (se / n as f64)).log10()
}

/// VRS parity gate: per-pixel depth, exact silhouette, and at least `min_psnr` on colour.
pub(super) fn assert_vrs_parity(exact: &RenderTarget, vrs: &RenderTarget, min_psnr: f64) {
    assert_eq!(
        exact.depth.as_deref(),
        vrs.depth.as_deref(),
        "VRS depth is not per-pixel"
    );
    let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
    let mut max_diff = 0u8;
    for (ce, cv) in pe.chunks_exact(4).zip(pv.chunks_exact(4)) {
        assert_eq!(ce[3] != 0, cv[3] != 0, "VRS changed the silhouette");
        if ce[3] == 0 {
            assert_eq!(ce, cv, "VRS wrote outside the triangle");
        }
        for c in 0..3 {
            max_diff = max_diff.max(ce[c].abs_diff(cv[c]));
        }
    }
    let p = psnr(exact, vrs);
    println!("VRS parity: {p:.2} dB (max channel diff {max_diff})");
    assert!(
        p >= min_psnr,
        "PSNR {p:.2} dB below the {min_psnr} dB gate (max channel diff {max_diff})"
    );
}

/// Renders one triangle draw with an explicit sampler and optional VRS, returning the
/// target and the number of quad centres the draw queued through VRS.
pub(super) fn render_with_sampler(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    vrs: bool,
    samplers: &dyn TextureSampler,
) -> (RenderTarget, usize) {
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
    (t, raster.vrs_quads_pushed)
}

/// A 32x32 RGBA8 ramp whose texel values are exactly linear, so bilinear filtering is
/// globally affine and a quad-centre sample matches the four pixel samples bit for bit.
pub(super) fn linear_texture() -> Texture {
    let mut bytes = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32u32 {
        for x in 0..32u32 {
            bytes.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, ((x + y) * 4) as u8, 255]);
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        32,
        32,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("texture upload");
    tex
}

/// A `size` cube map whose six faces hold the same smooth quadratic gradient.
pub(super) fn rgba_cube(size: u32) -> Texture {
    let mut tex = Texture::new(TextureTarget::CubeMap);
    let d = (size - 1).max(1) as f32;
    for face in 0..6 {
        let mut bytes = Vec::with_capacity((size * size * 4) as usize);
        for y in 0..size {
            for x in 0..size {
                let fx = x as f32 / d;
                let fy = y as f32 / d;
                bytes.extend_from_slice(&[
                    (fx * fx * 255.0) as u8,
                    (fy * fy * 255.0) as u8,
                    ((fx + fy) * 0.5 * 255.0) as u8,
                    255,
                ]);
            }
        }
        tex.upload_2d(
            face,
            0,
            size,
            size,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("cube upload");
    }
    tex.generate_mipmaps();
    tex
}

/// A `w x h` RGBA8 gradient, optionally with a full mip chain. Red and green are
/// quadratic ramps, so a 2x2 centre sample differs from the four pixel samples by a
/// fraction of a byte while the colour stays smooth enough for a tight PSNR gate.
pub(super) fn rgba_texture(w: u32, h: u32, mips: bool) -> Texture {
    let mut bytes = Vec::with_capacity((w * h * 4) as usize);
    let dx = (w - 1).max(1) as f32;
    let dy = (h - 1).max(1) as f32;
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / dx;
            let fy = y as f32 / dy;
            let r = (fx * fx * 255.0) as u8;
            let g = (fy * fy * 255.0) as u8;
            let b = ((fx + fy) * 0.5 * 255.0) as u8;
            bytes.extend_from_slice(&[r, g, b, 255]);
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
    if mips {
        tex.generate_mipmaps();
    }
    tex
}

pub(super) fn smooth_triangle() -> [ClipVertex; 3] {
    [
        varying(-1.0, -1.0, 0.0, 1.0, &[0.4, 0.5, 0.6, 1.0]),
        varying(1.0, -1.0, 0.0, 1.0, &[0.6, 0.5, 0.4, 1.0]),
        varying(-1.0, 1.0, 0.0, 1.0, &[0.5, 0.6, 0.5, 1.0]),
    ]
}

pub(super) fn f32_target(w: u32, h: u32) -> RenderTarget {
    let mut t = target(w, h);
    t.colors[0] = Some(ColorPlane::new_rgba32f(w, h));
    t
}

pub(super) fn f32_plane(t: &RenderTarget) -> &[f32] {
    match t.colors[0].as_ref().expect("color plane") {
        ColorPlane::Rgba32F(v) => v,
        _ => panic!("expected Rgba32F"),
    }
}

pub(super) fn assert_same_f32_target(actual: &RenderTarget, expected: &RenderTarget, label: &str) {
    let (a, b) = (f32_plane(actual), f32_plane(expected));
    assert_eq!(a.len(), b.len(), "{label}: plane length");
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert_eq!(x.to_bits(), y.to_bits(), "{label}: lane {i}");
    }
    let depth_bits = |t: &RenderTarget| {
        t.depth
            .as_ref()
            .map(|d| d.iter().map(|z| z.to_bits()).collect::<Vec<_>>())
    };
    assert_eq!(depth_bits(actual), depth_bits(expected), "{label}: depth");
    assert_eq!(actual.stencil, expected.stencil, "{label}: stencil");
}

pub(super) fn draw_f32_target(
    t: &mut RenderTarget,
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    vrs: bool,
    force_vm: bool,
) -> (u64, u64, usize) {
    let mut raster = Rasterizer::new();
    raster.set_vrs_2x2(vrs);
    raster.set_force_vm(force_vm);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        verts,
        prog,
        &[],
        &NullSampler,
        st,
        t,
        &mut vm,
    );
    (
        raster.native_evals,
        raster.f32_fast_flushes,
        raster.vrs_quads_pushed,
    )
}

pub(super) fn colored_fullscreen(z: f32, color: [f32; 4]) -> [ClipVertex; 3] {
    let mut tri = fullscreen(z);
    for v in &mut tri {
        v.varyings[..4].copy_from_slice(&color);
    }
    tri
}

/// A recognized micro tape on a float FBO must execute on `NativeFragKernel` and match
/// the VM bit for bit.
#[test]
pub(super) fn rgba32f_micro_tape_uses_native_kernel_and_matches_vm() {
    let prog = program(VS_VARY, FS_SMOOTH);
    assert!(matches!(
        fast_kernels::recognize(&prog, true),
        Some(NativeFragKernel::Micro(_))
    ));
    let verts = smooth_triangle();
    let mut st = state(32, 32);
    st.depth = depth_state();
    let mut native = f32_target(32, 32);
    let (native_evals, flushes, _) = draw_f32_target(&mut native, &prog, &st, &verts, false, false);
    assert!(
        native_evals > 0,
        "Rgba32F draw must execute the native kernel"
    );
    assert!(
        flushes > 0,
        "Rgba32F draw must take the batched float flush"
    );
    let mut vm = f32_target(32, 32);
    let (vm_evals, _, _) = draw_f32_target(&mut vm, &prog, &st, &verts, false, true);
    assert_eq!(vm_evals, 0, "force_vm must bypass the native kernel");
    assert_same_f32_target(&native, &vm, "micro tape native vs VM");
}

/// Opaque float draws take the batched quad writer and match the per-pixel path bit for bit,
/// including partial quads, depth writes, and forced alpha.
#[test]
pub(super) fn rgba32f_opaque_fast_flush_matches_per_pixel_reference() {
    let prog = program(VS_VARY, FS_SMOOTH);
    let (w, h) = (17u32, 13u32);
    let far = colored_fullscreen(0.0, [0.1, 0.9, 0.3, 1.0]);
    let near = colored_fullscreen(-0.5, [0.8, 0.2, 0.4, 1.0]);
    let part = [
        varying(-1.0, -1.0, -0.75, 1.0, &[0.2, 0.4, 0.6, 1.0]),
        varying(0.0, -1.0, -0.75, 1.0, &[0.6, 0.4, 0.2, 0.8]),
        varying(-1.0, 0.0, -0.75, 1.0, &[0.3, 0.7, 0.5, 0.5]),
    ];
    let mut verts = Vec::new();
    verts.extend_from_slice(&far);
    verts.extend_from_slice(&near);
    verts.extend_from_slice(&part);
    for force in [false, true] {
        for write_mask in [false, true] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: true,
                write_mask,
                func: CompareFunc::Lequal,
                ..DepthState::default()
            };
            st.force_opaque_alpha = force;
            let mut fast = f32_target(w, h);
            let (_, flushes, _) = draw_f32_target(&mut fast, &prog, &st, &verts, false, false);
            assert!(flushes > 0, "opaque float draw must use the batched flush");
            let generic = generic_state(st);
            let mut reference = f32_target(w, h);
            draw_f32_target(&mut reference, &prog, &generic, &verts, false, true);
            let label = format!("force={force} write_mask={write_mask}");
            assert_same_f32_target(&fast, &reference, &label);
        }
    }
    let vary_prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\n\
             void main() { gl_FragColor = v_color; }",
    );
    let mut st = state(w, h);
    st.depth = depth_state();
    let verts = smooth_triangle();
    let mut fast = f32_target(w, h);
    let (_, flushes, _) = draw_f32_target(&mut fast, &vary_prog, &st, &verts, false, false);
    assert!(
        flushes > 0,
        "trivial varying float draw must use the batched flush"
    );
    let mut reference = f32_target(w, h);
    let generic = generic_state(st);
    draw_f32_target(&mut reference, &vary_prog, &generic, &verts, false, true);
    assert_same_f32_target(&fast, &reference, "trivial varying shader");
}

/// Additive float blends load the destination, add the source, and store directly while
/// staying bit-identical to the per-pixel blend.
#[test]
pub(super) fn rgba32f_additive_fast_flush_matches_per_pixel_reference() {
    let prog = program(VS_VARY, FS_SMOOTH);
    let (w, h) = (17u32, 13u32);
    let make = || {
        let mut t = f32_target(w, h);
        if let Some(v) = t.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
            for (i, x) in v.iter_mut().enumerate() {
                *x = ((i % 29) as f32 - 7.0) * 0.25;
            }
        }
        t
    };
    let far = colored_fullscreen(0.0, [0.1, 0.9, 0.3, 1.0]);
    let near = colored_fullscreen(-0.5, [0.8, 0.2, 0.4, 1.0]);
    let part = [
        varying(-1.0, -1.0, -0.75, 1.0, &[0.2, 0.4, 0.6, 1.0]),
        varying(0.0, -1.0, -0.75, 1.0, &[0.6, 0.4, 0.2, 0.8]),
        varying(-1.0, 0.0, -0.75, 1.0, &[0.3, 0.7, 0.5, 0.5]),
    ];
    let mut verts = Vec::new();
    verts.extend_from_slice(&far);
    verts.extend_from_slice(&near);
    verts.extend_from_slice(&part);
    for force in [false, true] {
        for write_mask in [false, true] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: true,
                write_mask,
                func: CompareFunc::Lequal,
                ..DepthState::default()
            };
            st.blend = one_one_blend();
            st.force_opaque_alpha = force;
            let mut fast = make();
            let (_, flushes, _) = draw_f32_target(&mut fast, &prog, &st, &verts, false, false);
            assert!(
                flushes > 0,
                "additive float draw must use the batched flush"
            );
            let generic = generic_state(st);
            let mut reference = make();
            draw_f32_target(&mut reference, &prog, &generic, &verts, false, true);
            let label = format!("force={force} write_mask={write_mask}");
            assert_same_f32_target(&fast, &reference, &label);
        }
    }
}

/// Untested float draws (opaque and additive, overlapping triangles) take the strip
/// walk and stay bit-identical to the generic path in draw order, with and without VRS.
#[test]
pub(super) fn rgba32f_untested_overlapping_additive_matches_generic() {
    let prog = program(VS_VARY, FS_SMOOTH);
    let (w, h) = (37u32, 29u32);
    let make = || {
        let mut t = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false)
            .expect("f32 target");
        if let Some(v) = t.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
            for (i, x) in v.iter_mut().enumerate() {
                *x = ((i % 17) as f32 - 5.0) * 0.125;
            }
        }
        t
    };
    let tris: [[(f32, f32, [f32; 4]); 3]; 3] = [
        [
            (-1.0, -1.0, [0.5, 0.25, 0.75, 1.0]),
            (0.8, -0.4, [0.2, 0.6, 0.3, 1.0]),
            (-0.2, 1.0, [0.4, 0.4, 0.8, 1.0]),
        ],
        [
            (-0.8, 0.9, [0.6, 0.2, 0.1, 1.0]),
            (0.9, 0.5, [0.1, 0.8, 0.4, 1.0]),
            (0.3, -0.9, [0.7, 0.3, 0.6, 1.0]),
        ],
        [
            (-0.9, -0.6, [0.3, 0.9, 0.2, 1.0]),
            (0.7, 0.8, [0.8, 0.5, 0.1, 1.0]),
            (0.6, -0.8, [0.2, 0.2, 0.9, 1.0]),
        ],
    ];
    let mut verts = Vec::new();
    for tri in tris {
        for (x, y, c) in tri {
            verts.push(varying(x, y, 0.0, 1.0, &c));
        }
    }
    for (label, blend) in [
        ("additive", one_one_blend()),
        ("opaque", BlendState::default()),
    ] {
        let mut st = state(w, h);
        st.blend = blend;
        for vrs in [false, true] {
            let mut fast = make();
            let mut raster = Rasterizer::new();
            raster.set_vrs_2x2(vrs);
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
                raster.f32_fast_flushes > 0,
                "{label} vrs={vrs}: fast float flush"
            );
            let mut reference = make();
            let mut ref_raster = Rasterizer::new();
            ref_raster.set_vrs_2x2(vrs);
            let ref_st = if vrs {
                ref_raster.force_vrs_generic = true;
                st
            } else {
                generic_state(st)
            };
            let mut ref_vm = ShaderVm::new();
            ref_raster.draw_primitives(
                PrimitiveMode::Triangles,
                &verts,
                &prog,
                &[],
                &NullSampler,
                &ref_st,
                &mut reference,
                &mut ref_vm,
            );
            assert_same_f32_target(&fast, &reference, &format!("{label} vrs={vrs}"));
        }
    }
}

/// 2x2 VRS runs on float targets for opaque and additive draws: per-pixel depth and
/// silhouette stay exact while colour only drifts to the quad-centre sample.
#[test]
pub(super) fn rgba32f_vrs_matches_exact_for_opaque_and_additive() {
    let prog = program(VS_VARY, FS_SMOOTH);
    assert!(prog.fs.reflection.trivial.is_none());
    let verts = smooth_triangle();
    let (w, h) = (48u32, 48u32);
    let mut st = state(w, h);
    st.depth = depth_state();
    for additive in [false, true] {
        let mut state = st;
        if additive {
            state.blend = one_one_blend();
        }
        let make = || {
            let mut t = f32_target(w, h);
            if additive {
                if let Some(v) = t.colors[0].as_mut().and_then(ColorPlane::as_f32_mut) {
                    for px in v.chunks_exact_mut(4) {
                        px.copy_from_slice(&[0.1, 0.2, 0.3, 0.4]);
                    }
                }
            }
            t
        };
        let mut exact = make();
        let (_, _, exact_pushed) = draw_f32_target(&mut exact, &prog, &state, &verts, false, false);
        assert_eq!(exact_pushed, 0);
        let mut vrs = make();
        let (_, flushes, pushed) = draw_f32_target(&mut vrs, &prog, &state, &verts, true, false);
        assert!(pushed > 0, "Rgba32F VRS must queue quad centres");
        assert!(flushes > 0, "Rgba32F VRS must take the float flush");
        let depth_bits = |t: &RenderTarget| {
            t.depth
                .as_ref()
                .map(|d| d.iter().map(|z| z.to_bits()).collect::<Vec<_>>())
        };
        assert_eq!(
            depth_bits(&exact),
            depth_bits(&vrs),
            "VRS depth is not per-pixel"
        );
        let (ef, vf) = (f32_plane(&exact), f32_plane(&vrs));
        let floor = if additive { 0.4 } else { 0.0 };
        let mut max_diff = 0.0f32;
        for (idx, (ep, vp)) in ef.chunks_exact(4).zip(vf.chunks_exact(4)).enumerate() {
            let covered = ep[3] > floor;
            assert_eq!(covered, vp[3] > floor, "VRS changed silhouette at {idx}");
            if !covered {
                let eb: [u32; 4] = core::array::from_fn(|c| ep[c].to_bits());
                let vb: [u32; 4] = core::array::from_fn(|c| vp[c].to_bits());
                assert_eq!(eb, vb, "VRS wrote outside at {idx}");
                continue;
            }
            for c in 0..4 {
                max_diff = max_diff.max((ep[c] - vp[c]).abs());
            }
        }
        assert!(
            max_diff < 0.05,
            "VRS colour drift {max_diff} too high (additive={additive})"
        );
    }
}

/// A smooth lit triangle takes the 2x2 rate reduction: tiny colour error, native-resolution
/// silhouette and per-pixel depth. This also proves VRS activates in this harness.
#[test]
pub(super) fn vrs_2x2_activates_on_smooth_lit_triangle() {
    let prog = program(VS_VARY, FS_SMOOTH);
    assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
    assert!(!prog.fs.reflection.needs_quad_neighbours);
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = smooth_triangle();
    let exact = render_with_vrs(&prog, &st, &verts, 64, 64, false);
    let vrs = render_with_vrs(&prog, &st, &verts, 64, 64, true);

    let mae = covered_mae(&exact, &vrs);
    assert!(mae > 0.0, "VRS must actually shade quad centres");
    assert!(
        mae < 1.0,
        "smooth VRS colour error must stay under one byte: {mae}"
    );
    // Native-resolution depth writes must stay bit-identical to the per-pixel path.
    assert_eq!(
        exact.depth.as_deref(),
        vrs.depth.as_deref(),
        "VRS depth is not per-pixel"
    );
    // Coverage is native-resolution: the silhouette is exactly the exact path's.
    let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
    for (ce, cv) in pe.chunks_exact(4).zip(pv.chunks_exact(4)) {
        assert_eq!(ce[3] != 0, cv[3] != 0, "VRS changed the silhouette");
        if ce[3] == 0 {
            assert_eq!(ce, cv, "VRS wrote outside the triangle");
        }
    }
}

/// Curved specular meshes with narrow triangles must flush staged VRS lanes before overlap
/// flushes and sample partial quads inside the triangle rather than extrapolating outside.
#[test]
pub(super) fn vrs_2x2_curved_specular_mesh_avoids_stale_and_extrapolated_speckles() {
    const VS_SPEC: &str = r#"
precision highp float;
attribute vec3 a_pos;
attribute vec3 a_norm;
varying vec3 v_norm;
void main() {
    v_norm = a_norm;
    gl_Position = vec4(a_pos, 1.0);
}
"#;
    const FS_SPEC: &str = r#"
precision highp float;
varying vec3 v_norm;
void main() {
    vec3 n = normalize(v_norm);
    vec3 l = normalize(vec3(0.4, 0.6, 0.7));
    vec3 h = normalize(l + vec3(0.0, 0.0, 1.0));
    float diff = max(dot(n, l), 0.0);
    float spec = pow(max(dot(n, h), 0.0), 64.0);
    vec3 c = vec3(0.18) + vec3(0.55) * diff + vec3(0.95) * spec;
    gl_FragColor = vec4(clamp(c, 0.0, 1.0), 1.0);
}
"#;
    let prog = program(VS_SPEC, FS_SPEC);
    let mut st = state(128, 128);
    st.depth = depth_state();

    // Thin curved spout-like tube (32 rings x 12 sides) producing dense narrow triangles.
    let (rings, sides) = (32usize, 12usize);
    let mut verts = Vec::with_capacity(rings * sides * 6);
    let push_v = |verts: &mut Vec<ClipVertex>, u: usize, v: usize| {
        let tu = u as f32 / rings as f32;
        let phi = (v % sides) as f32 * std::f32::consts::TAU / sides as f32;
        let cx = -0.75 + tu * 1.5;
        let cy = (tu * std::f32::consts::PI).sin() * 0.35;
        let r = 0.14 - tu * 0.05;
        let nx = phi.cos() * 0.25;
        let ny = phi.sin();
        let nz = phi.cos() * 0.968;
        let x = cx + nx * r;
        let y = cy + ny * r;
        let z = 0.2 - nz * r;
        let mut varyings = [0.0f32; MAX_VARYING_SLOTS];
        varyings[0] = nx;
        varyings[1] = ny;
        varyings[2] = nz;
        verts.push(ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings,
        });
    };
    for u in 0..rings {
        for v in 0..sides {
            push_v(&mut verts, u, v);
            push_v(&mut verts, u + 1, v);
            push_v(&mut verts, u + 1, v + 1);
            push_v(&mut verts, u, v);
            push_v(&mut verts, u + 1, v + 1);
            push_v(&mut verts, u, v + 1);
        }
    }

    let exact = render_with_vrs(&prog, &st, &verts, 128, 128, false);
    let vrs = render_with_vrs(&prog, &st, &verts, 128, 128, true);
    let (pe, pv) = (exact.primary_rgba8().unwrap(), vrs.primary_rgba8().unwrap());
    let luma = |buf: &[u8], x: usize, y: usize| -> i32 {
        let o = (y * 128 + x) * 4;
        (buf[o] as i32 + buf[o + 1] as i32 + buf[o + 2] as i32) / 3
    };
    let mut max_overshoot = 0i32;
    let mut speckles = 0usize;
    for y in 0..128usize {
        for x in 0..128usize {
            let o = (y * 128 + x) * 4;
            assert_eq!(
                pe[o + 3],
                pv[o + 3],
                "VRS must preserve native silhouette coverage"
            );
            if pe[o + 3] == 0 {
                continue;
            }
            let lv = luma(pv, x, y);
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let nx = (x as i32 + dx).clamp(0, 127) as usize;
                    let ny = (y as i32 + dy).clamp(0, 127) as usize;
                    if pe[(ny * 128 + nx) * 4 + 3] != 0 {
                        let l = luma(pe, nx, ny);
                        lo = lo.min(l);
                        hi = hi.max(l);
                    }
                }
            }
            let over = (lv - hi).max(lo - lv).max(0);
            max_overshoot = max_overshoot.max(over);
            if over > 12 {
                speckles += 1;
            }
        }
    }
    assert!(
            speckles == 0,
            "VRS produced {speckles} out-of-neighborhood speckles >12/255 (max_overshoot={max_overshoot})"
        );
}

/// Discard and `gl_FragCoord` shaders keep the per-pixel path, so their output is
/// bit-identical with VRS enabled: a quad-centre sample would move a cut edge or a
/// screen-space coordinate by a whole quad.
#[test]
pub(super) fn vrs_2x2_skips_discard_and_frag_coord_shaders() {
    let mut st = state(64, 64);
    st.depth = depth_state();

    const FS_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { if (v_color.r < 0.5) discard; gl_FragColor = v_color; }
"#;
    let discard = program(VS_VARY, FS_DISCARD);
    assert!(discard.fs.reflection.uses_discard);
    let verts = smooth_triangle();
    let exact = render_with_vrs(&discard, &st, &verts, 64, 64, false);
    let vrs = render_with_vrs(&discard, &st, &verts, 64, 64, true);
    assert_identical(&exact, &vrs);

    const FS_COORD: &str = r#"
precision highp float;
void main() {
    gl_FragColor = vec4(fract(gl_FragCoord.x / 8.0), fract(gl_FragCoord.y / 8.0), 0.0, 1.0);
}
"#;
    let coord = program(VS_BASIC, FS_COORD);
    assert_ne!(coord.fs.reflection.builtin_mask & FRAG_COORD_MASK, 0);
    let verts = smooth_triangle();
    let exact = render_with_vrs(&coord, &st, &verts, 64, 64, false);
    let vrs = render_with_vrs(&coord, &st, &verts, 64, 64, true);
    assert_identical(&exact, &vrs);
}

/// A non-mipmapped textured quad keeps the tight 16-independent-quad packing: with no
/// mip chain the sampler never reads lane derivatives, so a quad-centre sample is exact
/// up to the texture filter's own curvature.
#[test]
pub(super) fn vrs_2x2_activates_on_a_non_mipmapped_textured_quad() {
    const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
    let prog = program(VS_UV, FS_TEX);
    assert!(prog.fs.reflection.trivial.is_none(), "must use the VM path");
    assert!(
        prog.fs.reflection.needs_quad_neighbours,
        "texture2D reads lanes"
    );
    assert!(!prog.fs.uses_explicit_derivatives());
    let tex = linear_texture();
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    assert!(!bound.any_mip_or_dual_filter(), "no mip and equal filters");
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
    assert!(pushed > 0, "VRS must queue quad centres");
    assert_vrs_parity(&exact, &vrs, 34.0);
}

/// A mipmapped textured quad takes the 4x4 super-quad packing, whose 2-pixel lane spacing
/// is corrected by the coarse LOD bias, so it selects the same mip level as the per-pixel
/// path and stays inside the parity gate.
#[test]
pub(super) fn vrs_2x2_coarse_lod_matches_the_exact_mipmapped_quad() {
    const FS_TEX: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb * 0.75, 1.0); }
"#;
    let prog = program(VS_UV, FS_TEX);
    assert!(!prog.fs.uses_explicit_derivatives());
    let tex = rgba_texture(128, 128, true);
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    assert!(
        bound.any_mip_or_dual_filter(),
        "a mip chain needs the coarse packing"
    );
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
    assert!(pushed >= 4, "a coarse batch must push whole super-quads");
    assert_vrs_parity(&exact, &vrs, 34.0);
}

/// A mipmapped `textureCube` quad also takes the coarse packing and stays inside the
/// parity gate, proving the cube LOD bias on the raster path.
#[test]
pub(super) fn vrs_2x2_coarse_lod_matches_the_exact_cubemap_quad() {
    // Stay inside the +Z face so seamless filtering does not cross the synthetic 0..255
    // jump between adjacent `rgba_cube` faces on the outer pixel ring.
    const FS: &str = r#"
precision highp float;
uniform samplerCube u_cube;
varying vec2 v_uv;
void main() {
    vec3 d = vec3((v_uv * 2.0 - 1.0) * 0.9, 1.0);
    gl_FragColor = vec4(textureCube(u_cube, d).rgb * 0.75, 1.0);
}
"#;
    let prog = program(VS_UV, FS);
    assert!(
        prog.fs.reflection.needs_quad_neighbours,
        "textureCube reads lanes"
    );
    assert!(!prog.fs.uses_explicit_derivatives());
    let tex = rgba_cube(32);
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    assert!(
        bound.any_mip_or_dual_filter(),
        "a cube mip chain needs the coarse packing"
    );
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let exact = render_with_sampler(&prog, &st, &verts, 64, 64, false, &bound).0;
    let (vrs, pushed) = render_with_sampler(&prog, &st, &verts, 64, 64, true, &bound);
    assert!(pushed >= 4, "a coarse batch must push whole super-quads");
    assert_vrs_parity(&exact, &vrs, 34.0);
}
