// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Renderer conformance tests for shadow depth, filter gates, blend validation,
//! resize state, and generic vertex attributes.

use super::*;
use crate::shader::ir::TextureSampler;

/// Creates a 2D depth texture whose level 0 has `value` in every texel.
fn uniform_depth(value: f32) -> Texture {
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_depth_f32(0, 0, 2, 2, &[value; 4])
        .expect("depth upload");
    tex
}

/// Shadow sampler state with the given filter, wrap, and compare func.
fn shadow_state(filter: FilterMode, wrap: WrapMode, compare_func: u32) -> SamplerState {
    SamplerState {
        min_filter: filter,
        mag_filter: filter,
        mip_filter: MipFilterMode::None,
        wrap_s: wrap,
        wrap_t: wrap,
        compare_mode: 0x884E,
        compare_func,
        ..SamplerState::default()
    }
}

/// Asserts a 16-lane shadow sample returns `want` on every lane.
fn assert_shadow_lane16(out: &Lane16, want: f32, label: &str) {
    for (index, value) in out.to_array().iter().enumerate() {
        assert!(
            (value - want).abs() < 1e-6,
            "{label} lane {index}: got {value}, want {want}"
        );
    }
}

#[test]
fn shadow_compare_clamps_depth32f_and_samples_implicit_mip_lod() {
    let u = Lane16::splat_f32(0.5);
    let v = Lane16::splat_f32(0.5);
    let active = Lane16::all_ones();
    // Raw readback keeps out-of-range values; clamping happens only at compare time.
    let stale = uniform_depth(2.0);
    let mut raw = [0.0f32; 4];
    assert!(stale.copy_level_depth_f32(0, 0, &mut raw));
    assert_eq!(raw[0], 2.0, "upload must not clamp raw depth");
    assert_eq!(raw[1], 2.0);

    // depth 2 with ref 1 under LESS: clamped depth 1 < 1 is false, unclamped 1 < 2 true.
    // depth -1 with ref 0 under LEQUAL: clamped depth 0 <= 0 is true, unclamped false.
    // NaN stays NaN and every comparison result is false, including NOTEQUAL.
    let cases = [
        (2.0f32, 1.0f32, 0x0201u32, 0.0f32, "depth > 1 clamp LESS"),
        (-1.0, 0.0, 0x0203, 1.0, "depth < 0 clamp LEQUAL"),
        (f32::NAN, 0.5, 0x0203, 0.0, "NaN depth LEQUAL"),
        (f32::NAN, 0.5, 0x0205, 0.0, "NaN depth NOTEQUAL"),
    ];
    for (depth, ref_z, func, want, label) in cases {
        let tex = uniform_depth(depth);
        let rz = Lane16::splat_f32(ref_z);
        for wrap in [WrapMode::ClampToEdge, WrapMode::Repeat] {
            for filter in [FilterMode::Nearest, FilterMode::Linear] {
                let state = shadow_state(filter, wrap, func);
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));
                let out = bound.sample_2d_shadow_16(0, &u, &v, &rz, &active);
                assert_shadow_lane16(&out, want, &format!("{label} {wrap:?} {filter:?}"));
            }
        }
    }

    // Cube shadow takes the scalar compare path, which clamps the same way.
    let mut cube = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        cube.upload_depth_f32(face, 0, 2, 2, &[-1.0; 4])
            .expect("cube depth");
    }
    let state = shadow_state(FilterMode::Nearest, WrapMode::ClampToEdge, 0x0203);
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &cube, state));
    let one = Lane16::splat_f32(1.0);
    let zero = Lane16::splat_f32(0.0);
    let zero_ref = Lane16::splat_f32(0.0);
    let cube_out = bound.sample_cube_shadow_16(0, &one, &zero, &zero, &zero_ref, &active);
    assert_shadow_lane16(&cube_out, 1.0, "cube scalar clamp");

    // 2D shadow implicit mip LOD: level 0 depth 0.2 (shadowed), level 1 depth 0.8 (lit).
    let mut mip = Texture::new(TextureTarget::Tex2D);
    mip.upload_depth_f32(0, 0, 2, 2, &[0.2; 4])
        .expect("level 0");
    mip.upload_depth_f32(0, 1, 1, 1, &[0.8]).expect("level 1");
    let mip_state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        compare_mode: 0x884E,
        compare_func: 0x0203,
        ..SamplerState::default()
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &mip, mip_state));
    assert!(
        bound.fast_shadow_unit(0).is_none(),
        "mip shadow chain must bypass the single-level fast unit"
    );
    let u_lane = Lane4::from_f32s(0.0, 0.75, 0.0, 0.75);
    let v_lane = Lane4::splat_f32(0.25);
    let lod = mip_state.implicit_lod(u_lane, v_lane, 2, 2);
    assert!(lod > 0.0 && lod < 1.0, "test LOD must straddle level 0/1");
    let u16 = Lane16([u_lane; 4]);
    let v16 = Lane16([v_lane; 4]);
    let refs = Lane16::splat_f32(0.5);
    let out = bound
        .sample_2d_shadow_16(0, &u16, &v16, &refs, &active)
        .to_array();
    for (index, value) in out.iter().enumerate() {
        assert!(
            (value - lod).abs() < 1e-5,
            "2D shadow mip blend lane {index}: got {value}, want {lod}"
        );
    }
    // Negative controls: no mip filter samples level 0 only, nearest mip rounds up.
    let no_mip = SamplerState {
        mip_filter: MipFilterMode::None,
        ..mip_state
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &mip, no_mip));
    assert_shadow_lane16(
        &bound.sample_2d_shadow_16(0, &u16, &v16, &refs, &active),
        0.0,
        "no mip filter",
    );
    let nearest_mip = SamplerState {
        mip_filter: MipFilterMode::Nearest,
        ..mip_state
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &mip, nearest_mip));
    assert_shadow_lane16(
        &bound.sample_2d_shadow_16(0, &u16, &v16, &refs, &active),
        1.0,
        "nearest mip filter",
    );
    let clamped_lod = SamplerState {
        max_lod: 0.0,
        ..mip_state
    };
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &mip, clamped_lod));
    assert_shadow_lane16(
        &bound.sample_2d_shadow_16(0, &u16, &v16, &refs, &active),
        0.0,
        "max_lod clamps to level 0",
    );

    // Cube shadow mip blend on the +X face with the same face-space LOD.
    let mut cube_mip = Texture::new(TextureTarget::CubeMap);
    for face in 0..6 {
        cube_mip
            .upload_depth_f32(face, 0, 2, 2, &[0.2; 4])
            .expect("cube level 0");
        cube_mip
            .upload_depth_f32(face, 1, 1, 1, &[0.8])
            .expect("cube level 1");
    }
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &cube_mip, mip_state));
    let x16 = Lane16::splat_f32(1.0);
    let y16 = Lane16::zero();
    let z_lane = Lane4::from_f32s(0.75, -0.75, 0.75, -0.75);
    let z16 = Lane16([z_lane; 4]);
    let cube_out = bound
        .sample_cube_shadow_16(0, &x16, &y16, &z16, &refs, &active)
        .to_array();
    for (index, value) in cube_out.iter().enumerate() {
        assert!(
            (value - lod).abs() < 1e-5,
            "cube shadow mip blend lane {index}: got {value}, want {lod}"
        );
    }

    // 2D array shadow mip blend on layer 1.
    let mut array = Texture::new(TextureTarget::Tex2DArray);
    let mut level0 = Vec::new();
    for depth in [0.1f32, 0.2] {
        for _ in 0..4 {
            level0.extend_from_slice(&depth.to_le_bytes());
        }
    }
    array
        .upload_3d(
            0,
            2,
            2,
            2,
            TexFormat::Depth32F,
            constants::DEPTH_COMPONENT,
            TexDataType::Float,
            Some(&level0),
            UnpackParams::default(),
        )
        .expect("array level 0");
    let level1: Vec<u8> = [0.8f32; 2]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    array
        .upload_3d(
            1,
            1,
            1,
            2,
            TexFormat::Depth32F,
            constants::DEPTH_COMPONENT,
            TexDataType::Float,
            Some(&level1),
            UnpackParams::default(),
        )
        .expect("array level 1");
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, &array, mip_state));
    let layers = Lane16::splat_f32(1.0);
    let array_out = bound
        .sample_2d_array_shadow_16(0, &u16, &v16, &layers, &refs, &active)
        .to_array();
    for (index, value) in array_out.iter().enumerate() {
        assert!(
            (value - lod).abs() < 1e-5,
            "array shadow mip blend lane {index}: got {value}, want {lod}"
        );
    }
}

/// Builds a WebGL 1 or WebGL 2 program sampling `u_tex` at the centre texel.
fn sampler_program(ctx: &mut GlContext, api: GlApi) -> u32 {
    match api {
        GlApi::WebGl2 => link(
            ctx,
            "#version 300 es\n\
             in vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }",
            "#version 300 es\n\
             precision highp float;\n\
             uniform sampler2D u_tex;\n\
             out vec4 fragColor;\n\
             void main() { fragColor = texture(u_tex, vec2(0.5, 0.5)); }",
        ),
        GlApi::WebGl1 => link(
            ctx,
            "precision highp float;\n\
             attribute vec2 a_pos;\n\
             void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }",
            "precision mediump float;\n\
             uniform sampler2D u_tex;\n\
             void main() { gl_FragColor = texture2D(u_tex, vec2(0.5, 0.5)); }",
        ),
    }
}

/// Uploads a 2x2 texture with `min`/`mag` filters and returns the centre pixel.
fn draw_sampled_pixel(
    ctx: &mut GlContext,
    prog: u32,
    internal: u32,
    ty: u32,
    data: &[u8],
    min: u32,
    mag: u32,
) -> [u8; 4] {
    ctx.use_program(prog);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        internal,
        2,
        2,
        constants::RGBA,
        ty,
        Some(data),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {internal:#x}");
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        min as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        mag as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let location = ctx.get_uniform_location(prog, "u_tex");
    assert!(location >= 0);
    ctx.uniform1i(location, 0);
    covering_triangle(ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "draw {internal:#x}");
    let px = ctx.read_pixels(4, 4, 1, 1);
    [px[0], px[1], px[2], px[3]]
}

fn red_float_rgba() -> Vec<u8> {
    let texel = [1.0f32, 0.0, 0.0, 1.0];
    texel
        .iter()
        .cycle()
        .take(16)
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn red_half_rgba() -> Vec<u8> {
    let texel = [0x3c00u16, 0x0000, 0x0000, 0x3c00];
    texel
        .iter()
        .cycle()
        .take(16)
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

#[test]
fn float_and_half_float_linear_filter_requires_extension() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let float_bytes = red_float_rgba();
    let half_bytes = red_half_rgba();

    // WebGL 2: float32 linear needs OES_texture_float_linear; half-float linear is core.
    let mut ctx = context(GlApi::WebGl2);
    let prog = sampler_program(&mut ctx, GlApi::WebGl2);
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA32F,
            constants::FLOAT,
            &float_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        BLACK,
        "WebGL 2 float32 linear must be incomplete without the extension"
    );
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA32F,
            constants::FLOAT,
            &float_bytes,
            constants::NEAREST,
            constants::NEAREST,
        ),
        RED,
        "WebGL 2 float32 nearest stays complete"
    );
    ctx.enable_extension("OES_texture_float_linear");
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA32F,
            constants::FLOAT,
            &float_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        RED,
        "WebGL 2 OES_texture_float_linear completes float32 linear"
    );
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA16F,
            constants::HALF_FLOAT,
            &half_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        RED,
        "WebGL 2 half-float linear filtering is core"
    );

    // WebGL 1: both float and half-float linear need their OES linear extensions.
    let mut ctx = context(GlApi::WebGl1);
    let prog = sampler_program(&mut ctx, GlApi::WebGl1);
    ctx.enable_extension("OES_texture_float");
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::FLOAT,
            &float_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        BLACK,
        "WebGL 1 float linear must be incomplete without the extension"
    );
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::FLOAT,
            &float_bytes,
            constants::NEAREST,
            constants::NEAREST,
        ),
        RED,
        "WebGL 1 float nearest stays complete"
    );
    ctx.enable_extension("OES_texture_float_linear");
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::FLOAT,
            &float_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        RED,
        "WebGL 1 OES_texture_float_linear completes float linear"
    );
    ctx.enable_extension("OES_texture_half_float");
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::HALF_FLOAT_OES,
            &half_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        BLACK,
        "WebGL 1 half-float linear must be incomplete without the extension"
    );
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::HALF_FLOAT_OES,
            &half_bytes,
            constants::NEAREST,
            constants::NEAREST,
        ),
        RED,
        "WebGL 1 half-float nearest stays complete"
    );
    ctx.enable_extension("OES_texture_half_float_linear");
    assert_eq!(
        draw_sampled_pixel(
            &mut ctx,
            prog,
            constants::RGBA,
            constants::HALF_FLOAT_OES,
            &half_bytes,
            constants::LINEAR,
            constants::LINEAR,
        ),
        RED,
        "WebGL 1 OES_texture_half_float_linear completes half-float linear"
    );
}

#[test]
fn blend_func_rejects_constant_color_and_constant_alpha_combination() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.blend_func(constants::SRC_ALPHA, constants::ONE_MINUS_SRC_ALPHA);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let check_unchanged = |ctx: &mut GlContext, label: &str| {
        assert_eq!(
            ctx.get_parameter(constants::BLEND_SRC_RGB),
            ParameterValue::Int(constants::SRC_ALPHA as i32),
            "{label}: src rgb"
        );
        assert_eq!(
            ctx.get_parameter(constants::BLEND_DST_RGB),
            ParameterValue::Int(constants::ONE_MINUS_SRC_ALPHA as i32),
            "{label}: dst rgb"
        );
        assert_eq!(
            ctx.get_parameter(constants::BLEND_SRC_ALPHA),
            ParameterValue::Int(constants::SRC_ALPHA as i32),
            "{label}: src alpha"
        );
        assert_eq!(
            ctx.get_parameter(constants::BLEND_DST_ALPHA),
            ParameterValue::Int(constants::ONE_MINUS_SRC_ALPHA as i32),
            "{label}: dst alpha"
        );
    };
    let colors = [
        constants::CONSTANT_COLOR,
        constants::ONE_MINUS_CONSTANT_COLOR,
    ];
    let alphas = [
        constants::CONSTANT_ALPHA,
        constants::ONE_MINUS_CONSTANT_ALPHA,
    ];
    for color in colors {
        for alpha in alphas {
            for (src, dst) in [(color, alpha), (alpha, color)] {
                ctx.blend_func(src, dst);
                assert_eq!(
                    ctx.get_error(),
                    constants::INVALID_OPERATION,
                    "blendFunc({src:#x}, {dst:#x}) must fail"
                );
                check_unchanged(&mut ctx, "blendFunc rejection");
            }
        }
    }

    // Negative controls: constant color with non-constant alpha is valid for blendFunc.
    ctx.blend_func(constants::CONSTANT_COLOR, constants::ONE_MINUS_SRC_ALPHA);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.blend_func_separate(
        constants::CONSTANT_COLOR,
        constants::ONE,
        constants::CONSTANT_ALPHA,
        constants::ONE_MINUS_CONSTANT_ALPHA,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for color in colors {
        for alpha in alphas {
            for (src_rgb, dst_rgb) in [(color, alpha), (alpha, color)] {
                ctx.blend_func_separate(src_rgb, dst_rgb, constants::ONE, constants::ZERO);
                assert_eq!(
                    ctx.get_error(),
                    constants::INVALID_OPERATION,
                    "blendFuncSeparate({src_rgb:#x}, {dst_rgb:#x}) must fail"
                );
                assert_eq!(
                    ctx.get_parameter(constants::BLEND_SRC_RGB),
                    ParameterValue::Int(constants::CONSTANT_COLOR as i32),
                    "blendFuncSeparate rejection leaves src rgb"
                );
                assert_eq!(
                    ctx.get_parameter(constants::BLEND_DST_RGB),
                    ParameterValue::Int(constants::ONE as i32),
                    "blendFuncSeparate rejection leaves dst rgb"
                );
            }
        }
    }
}

#[test]
fn resize_preserves_viewport_and_scissor_box() {
    let mut ctx = context(GlApi::WebGl1);
    assert_eq!(
        ctx.get_parameter(constants::VIEWPORT),
        ParameterValue::Ints(vec![0, 0, 8, 8]),
        "initial viewport is the canvas size"
    );
    assert_eq!(
        ctx.get_parameter(constants::SCISSOR_BOX),
        ParameterValue::Ints(vec![0, 0, 8, 8]),
        "initial scissor box is the canvas size"
    );
    ctx.viewport(1, 2, 3, 4);
    ctx.scissor(5, 6, 7, 8);
    ctx.resize(16, 16).expect("resize");
    assert_eq!(
        ctx.get_parameter(constants::VIEWPORT),
        ParameterValue::Ints(vec![1, 2, 3, 4]),
        "resize preserves viewport"
    );
    assert_eq!(
        ctx.get_parameter(constants::SCISSOR_BOX),
        ParameterValue::Ints(vec![5, 6, 7, 8]),
        "resize preserves scissor box"
    );
    // Negative control: the preserved viewport clips drawing after the resize.
    ctx.viewport(0, 0, 4, 4);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.resize(8, 8).expect("resize");
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        &ctx.read_pixels(1, 1, 1, 1)[..4],
        &[255, 0, 0, 255],
        "pixel inside the preserved viewport draws"
    );
    assert_eq!(
        &ctx.read_pixels(6, 6, 1, 1)[..4],
        &[0, 0, 0, 255],
        "pixel outside the preserved viewport stays clear"
    );
}

#[test]
fn generic_vertex_attrib_persists_across_vao_switch() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "#version 300 es\n\
         in vec2 a_pos;\n\
         in vec4 a_tint;\n\
         out vec4 v_tint;\n\
         void main() { v_tint = a_tint; gl_Position = vec4(a_pos, 0.0, 1.0); }",
        "#version 300 es\n\
         precision highp float;\n\
         in vec4 v_tint;\n\
         out vec4 fragColor;\n\
         void main() { fragColor = v_tint; }",
    );
    let pos_loc = ctx.get_attrib_location(prog, "a_pos");
    let tint_loc = ctx.get_attrib_location(prog, "a_tint");
    assert!(pos_loc >= 0 && tint_loc >= 0, "attribute locations");
    let pos_loc = pos_loc as u32;
    let tint_loc = tint_loc as u32;

    let setup_vao = |ctx: &mut GlContext| -> u32 {
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut vertices = Vec::new();
        for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
        ctx.vertex_attrib_pointer(pos_loc, 2, constants::FLOAT, false, 8, 0);
        ctx.enable_vertex_attrib_array(pos_loc);
        vao
    };
    let vao_a = setup_vao(&mut ctx);
    let vao_b = setup_vao(&mut ctx);

    ctx.bind_vertex_array(vao_a);
    ctx.vertex_attrib_i4i(tint_loc, 2, 3, 4, 5);
    assert_eq!(
        ctx.get_vertex_attrib(tint_loc, constants::CURRENT_VERTEX_ATTRIB),
        Some(ParameterValue::Floats(vec![2.0, 3.0, 4.0, 5.0])),
        "generic integer attribute"
    );
    ctx.vertex_attrib_i4ui(tint_loc, 6, 7, 8, 9);
    assert_eq!(
        ctx.get_vertex_attrib(tint_loc, constants::CURRENT_VERTEX_ATTRIB),
        Some(ParameterValue::Floats(vec![6.0, 7.0, 8.0, 9.0])),
        "generic unsigned attribute"
    );
    ctx.vertex_attrib_4f(tint_loc, 0.0, 1.0, 0.0, 1.0);
    assert_eq!(
        ctx.get_vertex_attrib(tint_loc, constants::CURRENT_VERTEX_ATTRIB),
        Some(ParameterValue::Floats(vec![0.0, 1.0, 0.0, 1.0])),
        "generic attribute written on vao A"
    );
    ctx.bind_vertex_array(vao_b);
    assert_eq!(
        ctx.get_vertex_attrib(tint_loc, constants::CURRENT_VERTEX_ATTRIB),
        Some(ParameterValue::Floats(vec![0.0, 1.0, 0.0, 1.0])),
        "generic attribute persists after switching to vao B"
    );

    let draw = |ctx: &mut GlContext, vao: u32| -> [u8; 4] {
        ctx.use_program(prog);
        ctx.bind_vertex_array(vao);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let px = ctx.read_pixels(4, 4, 1, 1);
        [px[0], px[1], px[2], px[3]]
    };
    assert_eq!(
        draw(&mut ctx, vao_a),
        [0, 255, 0, 255],
        "vao A uses its generic green tint"
    );
    assert_eq!(
        draw(&mut ctx, vao_b),
        [0, 255, 0, 255],
        "vao B sees the context-level green tint"
    );

    // Writing while vao B is bound updates the context state seen by vao A too.
    ctx.bind_vertex_array(vao_b);
    ctx.vertex_attrib_4f(tint_loc, 1.0, 0.0, 0.0, 1.0);
    ctx.bind_vertex_array(vao_a);
    assert_eq!(
        ctx.get_vertex_attrib(tint_loc, constants::CURRENT_VERTEX_ATTRIB),
        Some(ParameterValue::Floats(vec![1.0, 0.0, 0.0, 1.0])),
        "vao A reports the latest context-level tint"
    );
    assert_eq!(
        draw(&mut ctx, vao_a),
        [255, 0, 0, 255],
        "vao A draws the updated context-level red tint"
    );
}
