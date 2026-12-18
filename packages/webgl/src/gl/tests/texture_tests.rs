// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Texture, sampler, readback, quality, and clip tests.

use super::*;

#[test]
fn texture_cube_lod_ext_returns_the_requested_level() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("EXT_shader_texture_lod");
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    for face in 0..6u32 {
        let target = constants::TEXTURE_CUBE_MAP_POSITIVE_X + face;
        // Level 0 is red, level 1 is green, so the sampled level is unambiguous.
        ctx.tex_image_2d(
            target,
            0,
            constants::RGBA,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[
                255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
            ]),
        );
        ctx.tex_image_2d(
            target,
            1,
            constants::RGBA,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[0, 255, 0, 255]),
        );
    }
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MAG_FILTER,
        constants::LINEAR as i32,
    );
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec3 v_dir;\n\
             void main(){v_dir=vec3(a_pos,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
        "#extension GL_EXT_shader_texture_lod : require\nprecision mediump float;\n\
             uniform samplerCube u_cube;\nvarying vec3 v_dir;\n\
             void main(){gl_FragColor=textureCubeLodEXT(u_cube, v_dir, 1.0);}",
    );
    ctx.use_program(prog);
    let cube_uniform = ctx.get_uniform_location(prog, "u_cube");
    ctx.uniform1i(cube_uniform, 0);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let pixel = center_pixel(&mut ctx);
    assert_eq!(
        &pixel[0..3],
        &[0, 255, 0],
        "textureCubeLodEXT must sample level 1"
    );
}

/// Binds a red 2D texture and an array/3D texture to unit 0, then returns the sampled
/// colour for each `u_layer`, proving the draw reads the sampler's own target.
#[test]
fn live_draw_reads_array_and_3d_bindings_not_the_2d_slot() {
    let mut ctx = context(GlApi::WebGl2);
    let red = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, red);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[255, 0, 0, 255]),
    );

    let array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::RGBA8,
        1,
        1,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0, 255, 0, 255, 0, 0, 255, 255]),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );

    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        1,
        1,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0, 255, 0, 255, 0, 0, 255, 255]),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_3D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_3D,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    // Keep the red 2D texture bound to the same unit; it must never win the lookup.
    ctx.bind_texture(constants::TEXTURE_2D, red);
    ctx.active_texture(constants::TEXTURE0);

    let array_prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform highp sampler2DArray u_arr;\nuniform float u_layer;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_arr,vec3(v_uv,u_layer));}",
    );
    ctx.use_program(array_prog);
    let arr_loc = ctx.get_uniform_location(array_prog, "u_arr");
    let layer_loc = ctx.get_uniform_location(array_prog, "u_layer");
    ctx.uniform1i(arr_loc, 0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.uniform1f(layer_loc, 0.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        &center_pixel(&mut ctx)[0..3],
        &[0, 255, 0],
        "array layer 0 is green"
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform1f(layer_loc, 1.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        &center_pixel(&mut ctx)[0..3],
        &[0, 0, 255],
        "array layer 1 is blue"
    );

    let vol_prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform highp sampler3D u_vol;\nuniform float u_z;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_vol,vec3(v_uv,u_z));}",
    );
    ctx.use_program(vol_prog);
    let vol_loc = ctx.get_uniform_location(vol_prog, "u_vol");
    let z_loc = ctx.get_uniform_location(vol_prog, "u_z");
    ctx.uniform1i(vol_loc, 0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform1f(z_loc, 0.25);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        &center_pixel(&mut ctx)[0..3],
        &[0, 255, 0],
        "3D slice 0 is green"
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform1f(z_loc, 0.75);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        &center_pixel(&mut ctx)[0..3],
        &[0, 0, 255],
        "3D slice 1 is blue"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// A vertex and a fragment sampler that both number their slot 0 must stay separate.
#[test]
fn vertex_and_fragment_samplers_on_slot_zero_do_not_collide() {
    let mut ctx = context(GlApi::WebGl2);
    // Unit 0 holds a red 2D texture; unit 1 holds a green 2D array.
    ctx.active_texture(constants::TEXTURE0);
    let red = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, red);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[255, 0, 0, 255]),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.active_texture(constants::TEXTURE1);
    let green = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, green);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::RGBA8,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0, 255, 0, 255]),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.active_texture(constants::TEXTURE0);

    // Each stage numbers its samplers from 0, so `u_vsTex` and `u_fsTex` share slot 0.
    let prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             uniform highp sampler2DArray u_vsTex;\nout vec4 v_vs;\n\
             void main(){v_vs=texture(u_vsTex,vec3(0.5,0.5,0.0));\
             gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nin vec4 v_vs;\n\
             uniform sampler2D u_fsTex;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(texture(u_fsTex,vec2(0.5)).r,v_vs.g,0.0,1.0);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_fsTex"), 0);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_vsTex"), 1);

    // Negative control: one shared slot table kept only one unit and one target here.
    let program = ctx.programs.get(&prog).expect("program");
    assert_eq!(&*program.fs_sampler_slots, &[0u8]);
    assert_eq!(&*program.vs_sampler_slots, &[0u8]);
    assert_eq!(program.fs_sampler_units[0], 0);
    assert_eq!(program.vs_sampler_units[0], 1);
    assert_eq!(program.fs_sampler_targets[0], TextureTarget::Tex2D);
    assert_eq!(program.vs_sampler_targets[0], TextureTarget::Tex2DArray);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        &center_pixel(&mut ctx)[0..3],
        &[255, 255, 0],
        "vertex green and fragment red must both read their own texture"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// A draw stores only `5 + vary_stride` floats per vertex, not a fixed 276-byte vertex.
#[test]
fn draws_store_compact_clip_vertices_at_the_live_stride() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec4 v_color;\n\
             void main(){v_color=vec4(a_pos,0.0,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut vertices = Vec::new();
    for index in 0..300 {
        let x = -1.0 + (index % 20) as f32 * 0.1;
        let y = -1.0 + (index / 20) as f32 * 0.1;
        for value in [x, y] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 300);

    let stride = ctx.clip_verts.stride();
    assert_eq!(stride, 5 + 4, "one vec4 varying keeps 9 floats per vertex");
    assert_eq!(ctx.clip_verts.len(), 300);
    assert_eq!(ctx.clip_verts.flat().len(), 300 * stride);
    // Negative control: the fixed `ClipVertex` this replaced is far larger per vertex.
    assert!(
        size_of::<ClipVertex>() >= 4 * stride * size_of::<f32>(),
        "compact vertex must be at least 4x smaller than ClipVertex"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn query_helpers_report_active_uniform_block_names() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             uniform Camera { vec4 u_eye; };\nuniform Light { vec4 u_pos; };\n\
             void main(){gl_Position=vec4(a_pos+u_eye.xy+u_pos.xy,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(1.0);}",
    );
    // Declaration order is the block index, as `getUniformBlockIndex` reports it.
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 0).as_deref(),
        Some("Camera")
    );
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 1).as_deref(),
        Some("Light")
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    assert_eq!(ctx.get_active_uniform_block_name(prog, 2), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // An unlinked program is a different error, and an unknown id is `INVALID_VALUE`.
    let unlinked = ctx.create_program();
    assert_eq!(ctx.get_active_uniform_block_name(unlinked, 0), None);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.get_active_uniform_block_name(9_999, 0), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn get_vertex_attrib_reports_every_pointer_property() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, true, 24, 12);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_divisor(0, 2);
    ctx.vertex_attrib_4f(0, 1.0, 2.0, 3.0, 4.0);

    // Every `VERTEX_ATTRIB_ARRAY_*` pname plus the generic value reads the bound VAO.
    let cases = [
        (
            constants::VERTEX_ATTRIB_ARRAY_ENABLED,
            ParameterValue::Bool(true),
        ),
        (constants::VERTEX_ATTRIB_ARRAY_SIZE, ParameterValue::Int(3)),
        (
            constants::VERTEX_ATTRIB_ARRAY_STRIDE,
            ParameterValue::Int(24),
        ),
        (
            constants::VERTEX_ATTRIB_ARRAY_TYPE,
            ParameterValue::Int(constants::FLOAT as i32),
        ),
        (
            constants::VERTEX_ATTRIB_ARRAY_NORMALIZED,
            ParameterValue::Bool(true),
        ),
        (
            constants::VERTEX_ATTRIB_ARRAY_INTEGER,
            ParameterValue::Bool(false),
        ),
        (
            constants::VERTEX_ATTRIB_ARRAY_DIVISOR,
            ParameterValue::Int(2),
        ),
        (
            constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING,
            ParameterValue::Int(vbo as i32),
        ),
        (
            constants::CURRENT_VERTEX_ATTRIB,
            ParameterValue::Floats(vec![1.0, 2.0, 3.0, 4.0]),
        ),
    ];
    for (pname, expected) in cases {
        assert_eq!(
            ctx.get_vertex_attrib(0, pname),
            Some(expected),
            "pname {pname:#x}"
        );
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // `vertexAttribIPointer` is the only writer that reports an integer attribute.
    ctx.vertex_attrib_i_pointer(1, 2, constants::INT, 8, 0);
    assert_eq!(
        ctx.get_vertex_attrib(1, constants::VERTEX_ATTRIB_ARRAY_INTEGER),
        Some(ParameterValue::Bool(true))
    );
    assert_eq!(
        ctx.get_vertex_attrib(1, constants::VERTEX_ATTRIB_ARRAY_TYPE),
        Some(ParameterValue::Int(constants::INT as i32))
    );

    // An untouched attribute keeps the WebGL defaults.
    assert_eq!(
        ctx.get_vertex_attrib(2, constants::VERTEX_ATTRIB_ARRAY_SIZE),
        Some(ParameterValue::Int(4))
    );
    assert_eq!(
        ctx.get_vertex_attrib(2, constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
        Some(ParameterValue::Int(0))
    );

    let last = MAX_VERTEX_ATTRIBS as u32;
    assert_eq!(
        ctx.get_vertex_attrib(last, constants::VERTEX_ATTRIB_ARRAY_SIZE),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(ctx.get_vertex_attrib(0, constants::CULL_FACE), None);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn get_vertex_attrib_offset_reports_the_pointer_offset() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 12);
    assert_eq!(
        ctx.get_vertex_attrib_offset(0, constants::VERTEX_ATTRIB_ARRAY_POINTER),
        12
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Only `VERTEX_ATTRIB_ARRAY_POINTER` is a valid pname for the offset query.
    assert_eq!(
        ctx.get_vertex_attrib_offset(0, constants::VERTEX_ATTRIB_ARRAY_SIZE),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    let last = MAX_VERTEX_ATTRIBS as u32;
    assert_eq!(
        ctx.get_vertex_attrib_offset(last, constants::VERTEX_ATTRIB_ARRAY_POINTER),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn get_uniform_returns_values_in_the_webgl_shape() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision highp float;\nuniform float u_f;\nuniform vec4 u_v;\n\
             uniform mat4 u_m;\nuniform int u_i;\nuniform bool u_b;\n\
             uniform sampler2D u_s;\n\
             void main(){gl_FragColor=u_v*texture2D(u_s,vec2(0.5))*float(u_i)\
             *float(u_b)+u_m[0]+u_f;}",
    );
    ctx.use_program(prog);
    let loc = |ctx: &GlContext, name: &str| ctx.get_uniform_location(prog, name);
    let u_f = loc(&ctx, "u_f");
    let u_v = loc(&ctx, "u_v");
    let u_m = loc(&ctx, "u_m");
    let u_i = loc(&ctx, "u_i");
    let u_b = loc(&ctx, "u_b");
    let u_s = loc(&ctx, "u_s");
    assert!(u_f >= 0 && u_v >= 0 && u_m >= 0 && u_i >= 0 && u_b >= 0 && u_s >= 0);

    ctx.uniform1f(u_f, 0.25);
    ctx.uniform4f(u_v, 0.5, 0.75, 1.0, 0.0);
    let matrix: Vec<f32> = (0..16).map(|value| value as f32 * 0.5).collect();
    ctx.uniform_matrix4fv(u_m, false, &matrix);
    ctx.uniform1i(u_i, 7);
    ctx.uniform1i(u_b, 1);
    ctx.uniform1i(u_s, 3);

    assert_eq!(
        ctx.get_uniform(prog, u_f),
        Some(ParameterValue::Float(0.25))
    );
    assert_eq!(
        ctx.get_uniform(prog, u_v),
        Some(ParameterValue::Floats(vec![0.5, 0.75, 1.0, 0.0]))
    );
    assert_eq!(
        ctx.get_uniform(prog, u_m),
        Some(ParameterValue::Floats(matrix.clone()))
    );
    assert_eq!(ctx.get_uniform(prog, u_i), Some(ParameterValue::Int(7)));
    assert_eq!(ctx.get_uniform(prog, u_b), Some(ParameterValue::Bool(true)));
    assert_eq!(ctx.get_uniform(prog, u_s), Some(ParameterValue::Int(3)));

    // An out-of-range or negative location resolves to no value, as `getUniform` allows.
    assert_eq!(ctx.get_uniform(prog, -1), None);
    assert_eq!(ctx.get_uniform(prog, 9_999), None);
    assert_eq!(ctx.get_uniform(9_999, 0), None);
}

#[test]
fn srgb_fbo_round_trips_through_sampling_and_reports_its_encoding() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB8_ALPHA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
        ),
        ParameterValue::Int(constants::SRGB as i32)
    );
    ctx.clear_color(0.2159, 0.2159, 0.2159, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    // Unbinding flushes the sRGB plane into the attached texture.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert!(
        ctx.textures
            .get(&tex)
            .and_then(|t| t.level_format(0, 0))
            .is_some_and(TexFormat::is_srgb),
        "the sync must keep the sRGB level format"
    );

    let sample = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler2D u_tex;\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(texture(u_tex,v_uv).rgb,1.0);}",
    );
    ctx.use_program(sample);
    let loc = ctx.get_uniform_location(sample, "u_tex");
    ctx.uniform1i(loc, 0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let linear = ctx.read_pixels_typed(4, 4, 1, 1, constants::RGBA, constants::FLOAT);
    let red = f32::from_le_bytes(linear[0..4].try_into().unwrap());
    assert!(
        (red - 0.2159).abs() < 0.01,
        "sRGB FBO round-trip must decode to 0.2159, not 0.502: {red}"
    );

    // `texStorage2D(SRGB8_ALPHA8)` must tag its levels so sampling decodes 128.
    let storage = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, storage);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::SRGB8_ALPHA8, 1, 1);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[128, 128, 128, 255],
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_texture(constants::TEXTURE_2D, storage);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let stored = ctx.read_pixels_typed(4, 4, 1, 1, constants::RGBA, constants::FLOAT);
    let red = f32::from_le_bytes(stored[0..4].try_into().unwrap());
    assert!(
        (red - 0.2159).abs() < 0.01,
        "texStorage2D(SRGB8_ALPHA8) must decode 128 to 0.2159: {red}"
    );
}

#[test]
fn tex_storage_3d_array_keeps_layers_and_caps_depth() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
    ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 4, constants::RGBA8, 8, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("array texture");
    for level in 0..4 {
        assert_eq!(
            texture.level_depth(0, level),
            8,
            "array level {level} keeps 8 layers"
        );
    }

    let too_deep = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, too_deep);
    ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 1, constants::RGBA8, 8, 8, 257);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn read_pixels_typed_caps_the_source_read_before_allocating() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        api: GlApi::WebGl2,
        depth: false,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: 4096,
    })
    .expect("context");
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 1);
    ctx.pixel_storei(constants::PACK_ALIGNMENT, 4);
    let bytes = ctx.read_pixels_typed(0, 0, 1 << 20, 1, constants::RGBA, constants::UNSIGNED_BYTE);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert!(bytes.is_empty(), "an over-budget read allocates nothing");

    // Negative control: the same width without PACK_ROW_LENGTH is also rejected.
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 0);
    let bytes = ctx.read_pixels_typed(0, 0, 1 << 20, 1, constants::RGBA, constants::UNSIGNED_BYTE);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert!(bytes.is_empty());
}

#[test]
fn tex_image_3d_integer_source_charges_16_bytes_per_texel() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::RGBA32UI,
        2048,
        2048,
        2,
        constants::RGBA_INTEGER,
        constants::UNSIGNED_INT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);

    // Negative control: a small integer upload still fits the budget.
    let small = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, small);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::RGBA32UI,
        256,
        256,
        2,
        constants::RGBA_INTEGER,
        constants::UNSIGNED_INT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `EXT_texture_filter_anisotropic` answers Chrome's probe: a `16.0` capability, a silent
/// `texParameterf(1.0)`, `INVALID_VALUE` below it, and the stored value read back.
#[test]
fn anisotropic_filter_extension_matches_chrome() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_texture_filter_anisotropic");
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(16.0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        1.0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        0.0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(1.0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    // The integer entry point shares the check, and a larger request clamps to the cap.
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(16.0)
    );
    // Negative control: an unrelated pname still reports `INVALID_ENUM`.
    ctx.tex_parameteri(constants::TEXTURE_2D, 0x1234, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn get_parameter_answers_core_state_and_bindings() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::BLEND),
        ParameterValue::Bool(false)
    );
    ctx.enable(constants::BLEND);
    assert_eq!(
        ctx.get_parameter(constants::BLEND),
        ParameterValue::Bool(true)
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_TEST),
        ParameterValue::Bool(false)
    );
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    assert_eq!(
        ctx.get_parameter(constants::ARRAY_BUFFER_BINDING),
        ParameterValue::Int(buffer as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_FORMAT),
        ParameterValue::Int(constants::RGBA as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_TYPE),
        ParameterValue::Int(constants::UNSIGNED_BYTE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLES),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn texture_2d_and_cube_map_keep_separate_unit_bindings() {
    let mut ctx = context(GlApi::WebGl2);
    let tex2d = ctx.create_texture();
    let cube = ctx.create_texture();

    ctx.bind_texture(constants::TEXTURE_2D, tex2d);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[40, 120, 220, 255]),
    );

    // Binding a cube map on the same unit must not overwrite the 2D slot.
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    for face in 0..6u32 {
        ctx.tex_image_2d(
            constants::TEXTURE_CUBE_MAP_POSITIVE_X + face,
            0,
            constants::RGBA,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&[200, 30, 10, 255]),
        );
    }

    assert_eq!(
        ctx.get_parameter(constants::TEXTURE_BINDING_2D),
        ParameterValue::Int(tex2d as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::TEXTURE_BINDING_CUBE_MAP),
        ParameterValue::Int(cube as i32)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::LINEAR as i32)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_CUBE_MAP, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::NEAREST as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn get_parameter_and_unbound_fbo_attachment_rules_match_spec() {
    let mut ctx = context(GlApi::WebGl1);
    assert_eq!(
        ctx.get_parameter(constants::DITHER),
        ParameterValue::Bool(true)
    );
    assert_eq!(
        ctx.get_parameter(constants::BLEND_SRC_RGB),
        ParameterValue::Int(constants::ONE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::BLEND_DST_RGB),
        ParameterValue::Int(constants::ZERO as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::CULL_FACE_MODE),
        ParameterValue::Int(constants::BACK as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::FRONT_FACE),
        ParameterValue::Int(constants::CCW as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_FUNC),
        ParameterValue::Int(constants::LESS as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_ALPHA_TO_COVERAGE),
        ParameterValue::Bool(false)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE),
        ParameterValue::Bool(false)
    );
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(Vec::new())
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Attaching a texture or renderbuffer before its first bind must fail with INVALID_OPERATION.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let tex = ctx.create_texture();
    let rb = ctx.create_renderbuffer();
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Once bound to the matching target, attachment succeeds without error.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `VERTEX_ARRAY_BINDING` (0x85B5) reports the bound VAO, which the Boa fast path reads
/// to decide whether `bindVertexArray` needs a round trip.
#[test]
fn get_parameter_reports_the_bound_vertex_array() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(0));
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(vao as i32));
    ctx.bind_vertex_array(0);
    assert_eq!(ctx.get_parameter(0x85B5), ParameterValue::Int(0));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Clear/blend/depth state must answer `getParameter` instead of `INVALID_ENUM`.
#[test]
fn get_parameter_reports_clear_blend_and_depth_state() {
    let mut ctx = context(GlApi::WebGl2);
    // Negative control: the defaults are GL's defaults, not `Unsupported`.
    assert_eq!(
        ctx.get_parameter(constants::COLOR_CLEAR_VALUE),
        ParameterValue::Floats(vec![0.0, 0.0, 0.0, 0.0])
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_CLEAR_VALUE),
        ParameterValue::Float(1.0)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_CLEAR_VALUE),
        ParameterValue::Int(0)
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_RANGE),
        ParameterValue::Floats(vec![0.0, 1.0])
    );

    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    assert_eq!(
        ctx.get_parameter(constants::COLOR_CLEAR_VALUE),
        ParameterValue::Floats(vec![0.25, 0.5, 0.75, 1.0])
    );
    ctx.blend_color(0.1, 0.2, 0.3, 0.4);
    assert_eq!(
        ctx.get_parameter(constants::BLEND_COLOR),
        ParameterValue::Floats(vec![0.1, 0.2, 0.3, 0.4])
    );
    ctx.clear_depth(0.25);
    ctx.clear_stencil(7);
    ctx.depth_range(0.2, 0.8);
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_CLEAR_VALUE),
        ParameterValue::Float(0.25)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_CLEAR_VALUE),
        ParameterValue::Int(7)
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_RANGE),
        ParameterValue::Floats(vec![0.2, 0.8])
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn quality_is_exact_by_default_and_balanced_is_opt_in() {
    let mut ctx = context(GlApi::WebGl1);
    assert_eq!(ctx.quality(), GlQuality::exact());
    ctx.set_quality(GlQuality::balanced());
    assert_eq!(ctx.quality(), GlQuality::balanced());
    // The raster toggle follows the context so a later draw sees it immediately.
    assert_eq!(
        GlQuality::balanced().pressure_downscale_bytes,
        48 * 1024 * 1024
    );
}

/// `balanced` lowers the draw-time sampler copy only, so `getTexParameter` still reports
/// the spec-exact enum and the stored sampler keeps its `Linear` mip mode.
#[test]
fn bilinear_mipmaps_preserves_get_tex_parameter() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let pixels = [255u8, 128, 0, 255].repeat(64);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    ctx.set_quality(GlQuality::balanced());
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::LINEAR_MIPMAP_LINEAR as i32)
    );
    assert_eq!(
        ctx.textures.get(&tex).expect("texture").sampler.mip_filter,
        MipFilterMode::Linear,
        "the stored sampler must not be mutated"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Under memory pressure `balanced` box-downsamples a 1024x1024 upload to 512x512
/// instead of failing with `OUT_OF_MEMORY`.
#[test]
fn pressure_downscale_shrinks_a_1024_upload_to_512() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality {
        pressure_downscale_bytes: 1 << 20,
        ..GlQuality::exact()
    });
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let pixels = vec![128u8; 1024 * 1024 * 4];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1024,
        1024,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.textures.get(&tex).expect("texture").base_dims(),
        (512, 512),
        "the upload must be downsampled, not rejected"
    );
}

/// Negative control: with the exact quality the same 1024x1024 upload is stored at full
/// size, so the downscale is genuinely gated by `pressure_downscale_bytes`.
#[test]
fn exact_quality_keeps_a_1024_upload_full_size() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let pixels = vec![128u8; 1024 * 1024 * 4];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1024,
        1024,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.textures.get(&tex).expect("texture").base_dims(),
        (1024, 1024)
    );
}

/// A context whose vertex shader forwards explicit clip-space positions.
pub(super) fn clip_position_context(size: u32) -> GlContext {
    clip_position_context_with_budget(size, DEFAULT_MAX_MEMORY_BYTES)
}

/// The clip-position context at an explicit memory budget.
pub(super) fn clip_position_context_with_budget(size: u32, max_memory_bytes: usize) -> GlContext {
    let mut ctx = GlContext::new(ContextConfig {
        width: size,
        height: size,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes,
    })
    .expect("context");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec4 a_clip;\nvarying vec2 v_uv;\
             void main(){v_uv=a_clip.xy*0.5+0.5;gl_Position=a_clip;}",
        "precision mediump float;\nvarying vec2 v_uv;\
             void main(){gl_FragColor=vec4(v_uv,0.25,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx
}

/// Uploads clip-space `verts` as attribute 0 of the bound array buffer.
pub(super) fn upload_clip_verts(ctx: &mut GlContext, verts: &[[f32; 4]]) {
    let mut bytes = Vec::with_capacity(verts.len() * 16);
    for vertex in verts {
        for component in vertex {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
}

/// Uploads `indices` as the bound element array buffer, in 16-bit form.
pub(super) fn upload_short_indices(ctx: &mut GlContext, indices: &[u32]) {
    let mut bytes = Vec::with_capacity(indices.len() * 2);
    for index in indices {
        bytes.extend_from_slice(&(*index as u16).to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &bytes);
}

/// Eight shared vertices spread over a 63k index span, each referenced nine times.
pub(super) fn high_span_mesh() -> (Vec<[f32; 4]>, Vec<u32>) {
    let positions = [
        [-0.9f32, -0.8],
        [-0.3, -0.8],
        [0.3, -0.8],
        [0.9, -0.8],
        [-0.9, 0.8],
        [-0.3, 0.8],
        [0.3, 0.8],
        [0.9, 0.8],
    ];
    let slots = [0u32, 9000, 18000, 27000, 36000, 45000, 54000, 63000];
    let mut verts = vec![[0.0f32; 4]; 63_001];
    for (slot, position) in slots.iter().zip(positions) {
        verts[*slot as usize] = [position[0], position[1], 0.0, 1.0];
    }
    let quads = [(0usize, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6)];
    let mut indices = Vec::new();
    // Repeating the three quads keeps every vertex shared while staying inside one chunk.
    for _ in 0..4 {
        for (a, b, c, d) in quads {
            for corner in [a, b, c, a, c, d] {
                indices.push(slots[corner]);
            }
        }
    }
    (verts, indices)
}

/// A scrambled chunk of a 100k-vertex mesh shares its vertices across the whole span, so
/// the open-addressed path has to find them where the dense span table cannot.
#[test]
fn chunked_high_span_draw_shades_each_shared_vertex_once() {
    let vertices = 100_000u32;
    let chunk = 16_384usize;
    let mut verts = vec![[0.0f32; 4]; vertices as usize];
    for (index, vertex) in verts.iter_mut().enumerate() {
        let x = -1.0 + (index % 200) as f32 * 0.01;
        let y = -1.0 + (index / 200) as f32 * 0.002;
        *vertex = [x, y, 0.0, 1.0];
    }
    // 2,731 scattered vertices referenced about six times each, so the span is the mesh.
    let mut state = 12_345u32;
    let mut pool = Vec::new();
    for _ in 0..2_731 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        pool.push(state % vertices);
    }
    let mut indices = Vec::with_capacity(chunk);
    for _ in 0..chunk {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        indices.push(pool[(state as usize) % pool.len()]);
    }

    let mut ctx = clip_position_context(32);
    upload_clip_verts(&mut ctx, &verts);
    let elements = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
    let mut bytes = Vec::with_capacity(indices.len() * 4);
    for index in &indices {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &bytes);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(
        constants::TRIANGLES,
        indices.len() as i32,
        constants::UNSIGNED_INT,
        0,
    );
    assert!(
        ctx.used_verts.len() < 3_000,
        "{} unique",
        ctx.used_verts.len()
    );
    assert!(
        ctx.last_vertex_batches < 200,
        "{} batches for 16,384 indices: the span exceeded the dense table",
        ctx.last_vertex_batches
    );

    // Negative control: the same index count without sharing needs every index shaded.
    let sequential: Vec<u32> = (0..indices.len() as u32).collect();
    let mut sequential_bytes = Vec::with_capacity(sequential.len() * 4);
    for index in &sequential {
        sequential_bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &sequential_bytes);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(
        constants::TRIANGLES,
        sequential.len() as i32,
        constants::UNSIGNED_INT,
        0,
    );
    assert_eq!(
        ctx.last_vertex_batches, 1024,
        "16,384 unshared indices need 1,024 batches"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn high_span_indexed_mesh_dedups_without_changing_pixels() {
    let mut ctx = clip_position_context(32);
    let (verts, indices) = high_span_mesh();
    assert!(indices.len() >= 32);
    upload_clip_verts(&mut ctx, &verts);
    let elements = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
    upload_short_indices(&mut ctx, &indices);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(
        constants::TRIANGLES,
        indices.len() as i32,
        constants::UNSIGNED_SHORT,
        0,
    );
    assert_eq!(
        ctx.last_vertex_batches, 1,
        "eight unique vertices fit one batch"
    );
    let deduped = ctx.read_pixels(0, 0, 32, 32);
    assert!(
        deduped.chunks_exact(4).any(|pixel| pixel != [0, 0, 0, 255]),
        "the shared mesh painted nothing"
    );

    // Reference: one vertex per index, so the same triangles shade without sharing.
    let expanded: Vec<[f32; 4]> = indices.iter().map(|&i| verts[i as usize]).collect();
    upload_clip_verts(&mut ctx, &expanded);
    let sequential: Vec<u32> = (0..expanded.len() as u32).collect();
    upload_short_indices(&mut ctx, &sequential);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(
        constants::TRIANGLES,
        sequential.len() as i32,
        constants::UNSIGNED_SHORT,
        0,
    );
    assert_eq!(
        ctx.last_vertex_batches, 5,
        "72 vertices need five 16-lane batches"
    );
    assert_eq!(
        deduped,
        ctx.read_pixels(0, 0, 32, 32),
        "dedup changed the pixels"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// One triangle of each rejection class: winding, frustum, near plane and behind the eye.
pub(super) fn rejection_triangles() -> [[[f32; 4]; 3]; 6] {
    [
        [
            [-0.9, -0.9, 0.0, 1.0],
            [0.0, -0.9, 0.0, 1.0],
            [-0.45, 0.0, 0.0, 1.0],
        ],
        [
            [0.9, -0.9, 0.0, 1.0],
            [0.1, -0.9, 0.0, 1.0],
            [0.5, 0.0, 0.0, 1.0],
        ],
        [
            [2.0, -0.5, 0.0, 1.0],
            [3.0, -0.5, 0.0, 1.0],
            [2.5, 0.5, 0.0, 1.0],
        ],
        [
            [-0.5, 0.4, -2.0, 1.0],
            [0.5, 0.4, -2.0, 1.0],
            [0.0, 0.9, -2.0, 1.0],
        ],
        [
            [-0.8, 0.1, 0.0, 1.0],
            [0.8, 0.1, 0.0, 1.0],
            [0.0, 0.9, 0.0, -1.0],
        ],
        [
            [0.0, 0.0, 0.0, 1.0],
            [0.5, 0.5, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
        ],
    ]
}

#[test]
fn triangle_reject_drops_only_invisible_triangles() {
    let mut ctx = clip_position_context(32);
    let triangles = rejection_triangles();
    let build = |triangles: &[[[f32; 4]; 3]]| {
        let mut clip = ClipVerts::new();
        clip.begin(0);
        for triangle in triangles {
            for vertex in triangle {
                clip.flat_mut().extend_from_slice(vertex);
                clip.flat_mut().push(0.0);
            }
        }
        clip
    };
    let visible = &triangles[..5];

    // Culling off keeps both windings; the frustum rejects still apply.
    let state = ctx.draw_state_snapshot();
    let mut clip = build(visible);
    assert_eq!(clip.len(), 15);
    GlContext::reject_triangle_verts(&mut clip, &state, 32);
    assert_eq!(
        clip.len(),
        9,
        "front, back and the straddling triangle survive"
    );

    // A zero-area triangle is left for the rasterizer, which drops it for every winding.
    let mut degenerate = build(&triangles[5..]);
    GlContext::reject_triangle_verts(&mut degenerate, &state, 32);
    assert_eq!(degenerate.len(), 3);

    ctx.enable(constants::CULL_FACE);
    ctx.cull_face(constants::BACK);
    let state = ctx.draw_state_snapshot();
    let mut clip = build(visible);
    GlContext::reject_triangle_verts(&mut clip, &state, 32);
    assert_eq!(clip.len(), 6, "the back-facing triangle is culled");

    // Front-face culling keeps exactly the opposite winding.
    ctx.cull_face(constants::FRONT);
    let state = ctx.draw_state_snapshot();
    let mut clip = build(visible);
    GlContext::reject_triangle_verts(&mut clip, &state, 32);
    assert_eq!(
        clip.len(),
        6,
        "front-face culling keeps the back-facing triangle"
    );

    ctx.cull_face(constants::FRONT_AND_BACK);
    let state = ctx.draw_state_snapshot();
    let mut clip = build(visible);
    GlContext::reject_triangle_verts(&mut clip, &state, 32);
    assert_eq!(clip.len(), 0, "culling both windings drops every triangle");
}

#[test]
fn triangle_reject_keeps_every_visible_pixel() {
    let triangles = rejection_triangles();
    let front = [triangles[0], triangles[4]].concat();
    let back = [triangles[1], triangles[4]].concat();
    for (front_face, expected) in [(constants::CCW, &front), (constants::CW, &back)] {
        let mut ctx = clip_position_context(32);
        let all = triangles.concat();
        upload_clip_verts(&mut ctx, &all);
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
        ctx.front_face(front_face);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, all.len() as i32);
        let culled = ctx.read_pixels(0, 0, 32, 32);

        // Reference: only the visible triangles, with culling off so nothing is rejected.
        upload_clip_verts(&mut ctx, expected);
        ctx.disable(constants::CULL_FACE);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, expected.len() as i32);
        assert_eq!(
            culled,
            ctx.read_pixels(0, 0, 32, 32),
            "reject changed the pixels for front face {front_face}"
        );
        assert!(
            culled.chunks_exact(4).any(|pixel| pixel != [0, 0, 0, 255]),
            "the visible triangles painted nothing"
        );
    }

    let mut ctx = clip_position_context(32);
    let all = triangles.concat();
    upload_clip_verts(&mut ctx, &all);
    ctx.enable(constants::CULL_FACE);
    ctx.cull_face(constants::FRONT_AND_BACK);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, all.len() as i32);
    let empty = ctx.read_pixels(0, 0, 32, 32);
    assert!(
        empty.chunks_exact(4).all(|pixel| pixel == [0, 0, 0, 255]),
        "culling both windings drew something"
    );
}

/// Builds compact clip vertices from explicit clip-space positions.
pub(super) fn clip_verts_from(verts: &[[f32; 4]], vary_slots: usize) -> ClipVerts {
    let mut out = ClipVerts::new();
    out.begin(vary_slots);
    for (index, vertex) in verts.iter().enumerate() {
        out.flat_mut().extend_from_slice(vertex);
        out.flat_mut().push(1.0);
        for vary in 0..vary_slots {
            out.flat_mut().push(index as f32 * 0.25 + vary as f32);
        }
    }
    out
}

#[test]
fn fused_triangle_expansion_matches_raw_reject() {
    let verts: Vec<[f32; 4]> = rejection_triangles().concat();
    let ctx = clip_position_context(32);
    let base_state = ctx.draw_state_snapshot();
    let modes = [
        CullMode::None,
        CullMode::Back,
        CullMode::Front,
        CullMode::FrontAndBack,
    ];
    for vary_slots in [0usize, 2, 8] {
        let stride = CLIP_HEADER_FLOATS + vary_slots;
        let remap: Vec<u32> = (0..verts.len() as u32).collect();
        for &mode in &modes {
            for front_face in [FrontFace::Ccw, FrontFace::Cw] {
                for &(group, len) in &[(1usize, 18usize), (1, 20), (2, 36)] {
                    let mut repeated = Vec::with_capacity(verts.len() * group);
                    for _ in 0..group {
                        repeated.extend_from_slice(&verts);
                    }
                    let unique = clip_verts_from(&repeated, vary_slots);
                    let idx: Vec<u32> = (0..len as u32).map(|i| i % verts.len() as u32).collect();
                    for height in [32u32, 0] {
                        let mut state = base_state;
                        state.cull_mode = mode;
                        state.front_face = front_face;
                        let cull = TriangleCull::for_draw(&state, height, stride);

                        let mut fused = ClipVerts::new();
                        fused.begin(vary_slots);
                        GlContext::expand_dense_vertices(
                            &mut fused,
                            &unique,
                            stride,
                            verts.len(),
                            group,
                            &idx,
                            &remap,
                            0,
                            cull,
                            None,
                        );
                        let mut raw = ClipVerts::new();
                        raw.begin(vary_slots);
                        GlContext::expand_dense_vertices(
                            &mut raw,
                            &unique,
                            stride,
                            verts.len(),
                            group,
                            &idx,
                            &remap,
                            0,
                            TriangleCull::None,
                            None,
                        );
                        GlContext::reject_triangle_verts(&mut raw, &state, height);
                        assert_eq!(
                            fused.flat(),
                            raw.flat(),
                            "dense vary={vary_slots} mode={mode:?} ff={front_face:?} \
                                 group={group} len={len} height={height}"
                        );

                        let mut fused_sparse = ClipVerts::new();
                        fused_sparse.begin(vary_slots);
                        GlContext::expand_sparse_vertices(
                            &mut fused_sparse,
                            &unique,
                            stride,
                            verts.len(),
                            group,
                            &idx,
                            cull,
                            None,
                        );
                        let mut raw_sparse = ClipVerts::new();
                        raw_sparse.begin(vary_slots);
                        GlContext::expand_sparse_vertices(
                            &mut raw_sparse,
                            &unique,
                            stride,
                            verts.len(),
                            group,
                            &idx,
                            TriangleCull::None,
                            None,
                        );
                        GlContext::reject_triangle_verts(&mut raw_sparse, &state, height);
                        assert_eq!(
                            fused_sparse.flat(),
                            raw_sparse.flat(),
                            "sparse vary={vary_slots} mode={mode:?} ff={front_face:?} \
                                 group={group} len={len} height={height}"
                        );
                    }
                }
            }
        }
    }
    let unique = clip_verts_from(&verts, 2);
    let idx: Vec<u32> = (0..18u32).collect();
    for (w, h) in [(0i32, 32i32), (32, 0)] {
        let mut state = base_state;
        state.viewport.w = w;
        state.viewport.h = h;
        let cull = TriangleCull::for_draw(&state, 32, 7);
        let mut fused = ClipVerts::new();
        fused.begin(2);
        GlContext::expand_dense_vertices(
            &mut fused,
            &unique,
            7,
            verts.len(),
            1,
            &idx,
            &idx,
            0,
            cull,
            None,
        );
        let mut raw = ClipVerts::new();
        raw.begin(2);
        GlContext::expand_dense_vertices(
            &mut raw,
            &unique,
            7,
            verts.len(),
            1,
            &idx,
            &idx,
            0,
            TriangleCull::None,
            None,
        );
        GlContext::reject_triangle_verts(&mut raw, &state, 32);
        assert_eq!(fused.flat(), raw.flat(), "empty viewport {w}x{h}");
    }
}

#[test]
fn fused_cull_matches_cached_reject_and_preserves_raw_cache() {
    let verts: Vec<[f32; 4]> = rejection_triangles().concat();
    let mut reference = clip_position_context(32);
    let mut fused = clip_position_context_with_budget(32, 2 * 1024 * 1024);
    upload_clip_verts(&mut reference, &verts);
    upload_clip_verts(&mut fused, &verts);
    let modes = [
        None,
        Some(constants::BACK),
        Some(constants::FRONT),
        Some(constants::FRONT_AND_BACK),
    ];
    for (index, mode) in modes.into_iter().enumerate() {
        for ctx in [&mut reference, &mut fused] {
            match mode {
                Some(face) => {
                    ctx.enable(constants::CULL_FACE);
                    ctx.cull_face(face);
                }
                None => ctx.disable(constants::CULL_FACE),
            }
            ctx.clear_color(0.0, 0.0, 0.0, 1.0);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
        }
        assert_eq!(
            reference.read_pixels(0, 0, 32, 32),
            fused.read_pixels(0, 0, 32, 32),
            "pixels differ for cull mode {mode:?}"
        );
        assert_eq!(
            reference.clip_verts.flat(),
            fused.clip_verts.flat(),
            "clip verts differ for cull mode {mode:?}"
        );
        if index > 0 {
            assert!(
                reference.clip_cache_hits >= index as u64,
                "cache must be hit"
            );
        }
    }
    let stride = reference.clip_verts.stride();
    assert!(
        reference
            .clip_cache
            .entries
            .iter()
            .any(|entry| entry.indices.len() == verts.len()
                && entry.clip.len() == verts.len() * stride),
        "the clip cache must keep the raw pre-cull stream"
    );

    // Indexed dense dedup path: repeat the vertex list so the span is smaller than indices.
    let dense_indices: Vec<u32> = (0..verts.len() as u32 * 2)
        .map(|i| i % verts.len() as u32)
        .collect();
    let dense_elements = reference.create_buffer();
    reference.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, dense_elements);
    upload_short_indices(&mut reference, &dense_indices);
    let fused_elements = fused.create_buffer();
    fused.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, fused_elements);
    upload_short_indices(&mut fused, &dense_indices);
    for ctx in [&mut reference, &mut fused] {
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(
            constants::TRIANGLES,
            dense_indices.len() as i32,
            constants::UNSIGNED_SHORT,
            0,
        );
    }
    assert_eq!(
        reference.read_pixels(0, 0, 32, 32),
        fused.read_pixels(0, 0, 32, 32)
    );
    assert_eq!(reference.clip_verts.flat(), fused.clip_verts.flat());
    assert!(reference.clip_cache.entries.iter().any(|entry| {
        entry.indices.len() == dense_indices.len()
            && entry.clip.len() == dense_indices.len() * stride
    }));

    // Indexed sparse dedup path: one far vertex keeps the span at the index count.
    let mut sparse_verts = vec![[0.0f32; 4]; 66];
    sparse_verts[..verts.len()].copy_from_slice(&verts);
    sparse_verts[65] = verts[17];
    let base_indices: Vec<u32> = (0..18u32).collect();
    let mut sparse_indices = Vec::with_capacity(66);
    for _ in 0..3 {
        sparse_indices.extend_from_slice(&base_indices);
    }
    sparse_indices.extend_from_slice(&base_indices[..12]);
    sparse_indices[17] = 65;
    sparse_indices[35] = 65;
    sparse_indices[53] = 65;
    sparse_indices[65] = 65;
    for ctx in [&mut reference, &mut fused] {
        upload_clip_verts(ctx, &sparse_verts);
        let elements = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, elements);
        upload_short_indices(ctx, &sparse_indices);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(
            constants::TRIANGLES,
            sparse_indices.len() as i32,
            constants::UNSIGNED_SHORT,
            0,
        );
    }
    assert_eq!(
        reference.read_pixels(0, 0, 32, 32),
        fused.read_pixels(0, 0, 32, 32)
    );
    assert_eq!(reference.clip_verts.flat(), fused.clip_verts.flat());
    assert!(reference.clip_cache.entries.iter().any(|entry| {
        entry.indices.len() == sparse_indices.len()
            && entry.clip.len() == sparse_indices.len() * stride
    }));
}

#[test]
fn display_box_cap_resizes_the_backing_buffer_and_keeps_logical_state() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 1024,
        height: 1024,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    ctx.set_quality(GlQuality::balanced());
    assert_eq!(ctx.dimensions(), (1024, 1024));
    ctx.set_display_size(800, 600);
    assert_eq!(ctx.dimensions(), (800, 600));
    assert_eq!(ctx.logical_dimensions(), (1024, 1024));
    assert_eq!(ctx.framebuffer_rgba8().len(), 800 * 600 * 4);
    // Logical state keeps reporting the canvas the page asked for.
    assert_eq!(
        ctx.get_parameter(constants::VIEWPORT),
        ParameterValue::Ints(vec![0, 0, 1024, 1024])
    );
    assert_eq!(
        ctx.get_parameter(constants::SCISSOR_BOX),
        ParameterValue::Ints(vec![0, 0, 1024, 1024])
    );

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\
             void main(){gl_FragColor=vec4(0.2,0.6,0.9,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    let mut positions = Vec::new();
    for vertex in [
        [-1.0f32, -1.0],
        [1.0, -1.0],
        [-1.0, 1.0],
        [-1.0, 1.0],
        [1.0, -1.0],
        [1.0, 1.0],
    ] {
        for component in vertex {
            positions.extend_from_slice(&component.to_le_bytes());
        }
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);

    // A quad covering NDC must reach every backing pixel, and the logical readback must
    // return the full requested size sampled from that buffer.
    let pixels = ctx.read_pixels(0, 0, 1024, 1024);
    assert_eq!(pixels.len(), 1024 * 1024 * 4);
    let painted = &pixels[..4];
    assert_ne!(painted, [0, 0, 0, 255], "the quad painted nothing");
    assert!(
        pixels.chunks_exact(4).all(|pixel| pixel == painted),
        "the quad missed part of the backing buffer"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A sub-rect and an out-of-bounds read keep the requested logical size.
    let quarter = ctx.read_pixels(0, 0, 400, 300);
    assert_eq!(quarter.len(), 400 * 300 * 4);
    assert!(quarter.chunks_exact(4).all(|pixel| pixel == painted));
    let outside = ctx.read_pixels(-10, -10, 20, 20);
    assert_eq!(outside.len(), 20 * 20 * 4);
    // `PACK_ROW_LENGTH` still lays the resampled rows out, with the gaps left zero.
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 512);
    let packed = ctx.read_pixels(0, 0, 400, 2);
    assert_eq!(packed.len(), 512 * 2 * 4);
    assert!(packed[..400 * 4]
        .chunks_exact(4)
        .all(|pixel| pixel == painted));
    assert!(packed[400 * 4..512 * 4].iter().all(|byte| *byte == 0));
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // The cap only shrinks: a larger box leaves the buffer alone.
    ctx.set_display_size(2048, 2048);
    assert_eq!(ctx.dimensions(), (1024, 1024));
    ctx.set_display_size(0, 600);
    assert_eq!(ctx.dimensions(), (1024, 1024));

    // `resize` re-applies the cap while preserving the logical viewport.
    ctx.set_display_size(800, 600);
    ctx.resize(1200, 900).expect("resize");
    assert_eq!(ctx.dimensions(), (800, 600));
    assert_eq!(ctx.logical_dimensions(), (1200, 900));
    assert_eq!(
        ctx.get_parameter(constants::VIEWPORT),
        ParameterValue::Ints(vec![0, 0, 1024, 1024])
    );

    // Negative control: the exact quality never caps, so the box is a no-op.
    let mut exact = context(GlApi::WebGl2);
    exact.set_display_size(4, 4);
    assert_eq!(exact.dimensions(), (8, 8));
    assert_eq!(exact.logical_dimensions(), (8, 8));
}

/// Two identical static draws shade once: the second reuses the cached vertex output.
/// A VBO rewrite and a VS uniform change both miss, so the pixels follow the new input.
#[test]
fn static_clip_cache_hits_and_invalidates_on_vbo_and_uniform_writes() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nuniform vec2 u_shift;\n\
             void main(){gl_Position=vec4(a_pos+u_shift,0.0,1.0);}",
        "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let shift = ctx.get_uniform_location(prog, "u_shift");
    assert!(shift >= 0, "u_shift location");
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    // A triangle over the left half of the 8x8 target.
    let mut verts = Vec::new();
    for value in [-1.0f32, -1.0, 0.0, -1.0, -1.0, 1.0] {
        verts.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let first = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(ctx.clip_cache_hits, 0, "the first draw must shade");
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw must hit the cache");
    assert_eq!(
        ctx.read_pixels(0, 0, 8, 8),
        first,
        "a hit must be bit-identical"
    );

    // A VBO rewrite bumps the buffer version, so the key misses and the draw reshades.
    let mut moved = Vec::new();
    for value in [0.0f32, -1.0, 1.0, -1.0, 0.0, 1.0] {
        moved.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &moved);
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache_hits, 1, "a VBO write must miss the cache");
    let shifted = ctx.read_pixels(0, 0, 8, 8);
    assert_ne!(
        shifted, first,
        "the moved triangle must paint the right half"
    );
    assert_eq!(
        &shifted[(4 * 4)..(4 * 4 + 4)],
        &[255, 0, 0, 255],
        "right half is red"
    );
    assert_eq!(&shifted[0..4], &[0, 0, 0, 0], "left half stays blank");

    // A VS uniform change bumps `uniform_gen`, so the key misses again.
    ctx.uniform2f(shift, -1.0, 0.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache_hits, 1,
        "a uniform change must miss the cache"
    );
}

/// A cache hit with no rejected triangle borrows the cached stream instead of copying.
#[test]
fn clip_cache_hit_borrows_the_cached_stream_without_copying() {
    let mut ctx = clip_position_context(8);
    let verts = [
        [-0.9f32, -0.9, 0.0, 1.0],
        [0.0, -0.9, 0.0, 1.0],
        [-0.45, 0.0, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let first = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
    assert!(
        !ctx.clip_verts.flat().is_empty(),
        "the miss filled the scratch"
    );
    ctx.clip_verts.begin(0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
    assert!(
        ctx.clip_verts.flat().is_empty(),
        "the hit borrows the cached stream"
    );
    assert_eq!(
        ctx.read_pixels(0, 0, 8, 8),
        first,
        "the borrowed stream draws the pixels"
    );
    assert_ne!(first, vec![0u8; 64], "the triangle painted pixels");
}

/// A back-face-culled repeat draw borrows the cached culled stream without copying.
#[test]
fn clip_cache_reuses_culled_stream_without_copying_on_repeat_draw() {
    let mut ctx = clip_position_context(32);
    let triangles = rejection_triangles();
    let verts = [triangles[0], triangles[1]].concat();
    upload_clip_verts(&mut ctx, &verts);
    ctx.enable(constants::CULL_FACE);
    ctx.cull_face(constants::BACK);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
    let first = ctx.read_pixels(0, 0, 32, 32);
    assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
    assert_eq!(ctx.clip_cache.entries.len(), 1);
    let stride = ctx.clip_cache.entries[0].stride;
    assert_eq!(ctx.clip_cache.entries[0].clip.len(), verts.len() * stride);
    assert!(ctx.clip_cache.entries[0].culled_key.is_none());

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
    assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
    let entry = &ctx.clip_cache.entries[0];
    let state = ctx.draw_state_snapshot();
    assert_eq!(entry.culled_key, Some(ClipRejectKey::new(&state, 32)));
    let mut expected = entry.clip.clone();
    reject_triangle_flat(&mut expected, stride, &state, 32);
    assert_eq!(entry.culled.as_deref(), Some(expected.as_slice()));
    assert_eq!(
        expected.len(),
        3 * stride,
        "only the front triangle survives"
    );
    assert_eq!(ctx.read_pixels(0, 0, 32, 32), first);

    ctx.clip_verts.begin(0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
    assert_eq!(ctx.clip_cache_hits, 2, "the second repeat hits the cache");
    assert!(
        ctx.clip_verts.flat().is_empty(),
        "the hit borrows the culled stream"
    );
    assert_eq!(ctx.read_pixels(0, 0, 32, 32), first);
    assert_eq!(
        ctx.clip_cache.entries.len(),
        1,
        "no new cache entry was stored"
    );
}

/// Cull mode, front face and viewport changes rebuild a cached culled stream from raw.
#[test]
fn clip_cache_culled_stream_rejects_again_after_state_changes() {
    let verts = rejection_triangles().concat();
    let mut cached = clip_position_context(32);
    let mut reference = clip_position_context_with_budget(32, 2 * 1024 * 1024);
    upload_clip_verts(&mut cached, &verts);
    upload_clip_verts(&mut reference, &verts);
    for ctx in [&mut cached, &mut reference] {
        ctx.enable(constants::CULL_FACE);
        ctx.cull_face(constants::BACK);
    }
    let draw = |ctx: &mut GlContext| {
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, verts.len() as i32);
    };
    let assert_entry = |ctx: &GlContext| {
        let entry = &ctx.clip_cache.entries[0];
        let state = ctx.draw_state_snapshot();
        assert_eq!(entry.culled_key, Some(ClipRejectKey::new(&state, 32)));
        let mut expected = entry.clip.clone();
        reject_triangle_flat(&mut expected, entry.stride, &state, 32);
        assert_eq!(entry.culled.as_deref(), Some(expected.as_slice()));
    };
    draw(&mut cached);
    draw(&mut reference);
    draw(&mut cached);
    draw(&mut reference);
    assert_eq!(cached.clip_cache_hits, 1);
    assert_eq!(
        cached.read_pixels(0, 0, 32, 32),
        reference.read_pixels(0, 0, 32, 32)
    );
    let raw_clip = cached.clip_cache.entries[0].clip.clone();
    let stride = cached.clip_cache.entries[0].stride;
    assert_eq!(raw_clip.len(), verts.len() * stride);

    let mut previous_key = cached.clip_cache.entries[0].culled_key;
    let mut previous_culled = cached.clip_cache.entries[0].culled.clone();
    let changes: [fn(&mut GlContext); 3] = [
        |ctx| ctx.cull_face(constants::FRONT),
        |ctx| ctx.front_face(constants::CW),
        |ctx| ctx.viewport(0, 0, 0, 32),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        for ctx in [&mut cached, &mut reference] {
            change(ctx);
        }
        draw(&mut cached);
        draw(&mut reference);
        assert_eq!(
            cached.clip_cache_hits,
            2 + index as u64,
            "cache hit skips shading"
        );
        assert_eq!(
            cached.clip_cache.entries.len(),
            1,
            "state changes keep one entry"
        );
        assert_eq!(
            cached.clip_cache.entries[0].clip, raw_clip,
            "raw stream preserved"
        );
        assert_eq!(cached.clip_verts.flat(), reference.clip_verts.flat());
        assert_eq!(
            cached.read_pixels(0, 0, 32, 32),
            reference.read_pixels(0, 0, 32, 32),
            "stale culled geometry for state change {index}"
        );
        assert_entry(&cached);
        let key = cached.clip_cache.entries[0].culled_key;
        let culled = cached.clip_cache.entries[0].culled.clone();
        assert_ne!(
            key, previous_key,
            "state change must invalidate the culled key"
        );
        assert_ne!(
            culled, previous_culled,
            "state change must rebuild the culled stream"
        );
        previous_key = key;
        previous_culled = culled;
    }
    assert!(
        cached.clip_cache.entries[0]
            .culled
            .as_deref()
            .is_some_and(|culled| culled.is_empty()),
        "the negative viewport clears the culled stream"
    );
}

/// Consecutive buffer rewrites skip clip-cache hashing and stores, then recover when static.
#[test]
fn consecutive_buffer_rewrites_skip_clip_cache_stores_until_static_again() {
    let mut ctx = clip_position_context(8);
    let encode = |verts: &[[f32; 4]]| -> Vec<u8> {
        let mut bytes = Vec::with_capacity(verts.len() * 16);
        for vertex in verts {
            for value in vertex {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        bytes
    };
    let left = [
        [-0.9f32, -0.9, 0.0, 1.0],
        [0.0, -0.9, 0.0, 1.0],
        [-0.45, 0.0, 0.0, 1.0],
    ];
    let right = [
        [0.9f32, -0.9, 0.0, 1.0],
        [0.0, -0.9, 0.0, 1.0],
        [0.45, 0.0, 0.0, 1.0],
    ];
    let top = [
        [-0.8f32, 0.2, 0.0, 1.0],
        [0.0, 0.2, 0.0, 1.0],
        [-0.4, 0.9, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &left);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache.entries.len(),
        1,
        "first draw stores one entry"
    );
    ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&right));
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache.entries.len(),
        2,
        "the first rewrite stores its entry"
    );
    ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&top));
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache.entries.len(),
        2,
        "consecutive rewrites skip stores"
    );
    ctx.buffer_sub_data(constants::ARRAY_BUFFER, 0, &encode(&right));
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache.entries.len(),
        2,
        "rewrites keep skipping stores"
    );
    assert_eq!(ctx.clip_cache_hits, 0, "dynamic draws never hit");
    let painted = ctx.read_pixels(0, 0, 8, 8);
    assert_ne!(painted, vec![0u8; 64], "dynamic draws still paint");
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache.entries.len(), 3, "static draw stores again");
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache_hits, 1, "static repeat hits again");
    assert_eq!(
        ctx.read_pixels(0, 0, 8, 8),
        painted,
        "recovered cache matches pixels"
    );
}

/// A small tiled quad reports a dirty rect enclosing only its own 32x32 tiles, and
/// `take_dirty` resets the frame bitset for the next frame.
#[test]
fn frame_dirty_rect_tracks_only_the_drawn_tiles() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 256,
        height: 256,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    // Top-left pixel boundary to clip space for the 256-wide target.
    let cx = |px: f32| px / 256.0 * 2.0 - 1.0;
    let cy = |py: f32| 1.0 - py / 256.0 * 2.0;
    let mut verts = Vec::new();
    for (x, y) in [(64.0f32, 64.0f32), (96.0, 64.0), (64.0, 96.0)] {
        verts.extend_from_slice(&cx(x).to_le_bytes());
        verts.extend_from_slice(&cy(y).to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    // Start the frame tracker clean so the draw's tiles are the only ones reported.
    ctx.default_target.clear_frame_dirty_tiles();
    assert_eq!(ctx.frame_dirty_rect(), None, "a clean frame has no rect");
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.frame_dirty_rect(),
        Some([64, 64, 32, 32]),
        "the dirty rect must cover only the drawn 32x32 tile"
    );
    assert!(ctx.take_dirty(), "the draw marks the canvas dirty");
    assert_eq!(
        ctx.frame_dirty_rect(),
        None,
        "take_dirty resets the frame bitset"
    );
}

/// Syncing one scalar plane leaves the other deferred and dirty until its own bit syncs.
#[test]
fn sync_fbo_mask_materializes_only_requested_scalar_planes() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 4,
        height: 4,
        api: GlApi::WebGl2,
        depth: true,
        stencil: true,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let color = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, color);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let depth_stencil = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth_stencil);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH24_STENCIL8, 4, 4);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        color,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth_stencil,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        depth_stencil,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(0.25);
    ctx.clear_stencil(7);
    ctx.clear(
        constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT,
    );
    {
        let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
        assert!(target.is_depth_deferred());
        assert!(target.is_stencil_deferred());
    }
    // A color-only sync uploads the color plane and touches no scalar plane.
    ctx.sync_fbo_mask(fbo, 1);
    {
        let entry = ctx.framebuffers.get(&fbo).expect("fbo");
        assert!(entry.target.is_depth_deferred());
        assert!(entry.target.is_stencil_deferred());
        assert_eq!(
            entry.fbo_dirty_mask & (FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT),
            FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT
        );
    }
    // A depth-only sync materializes depth but leaves stencil deferred and dirty.
    ctx.sync_fbo_mask(fbo, FBO_DEPTH_DIRTY_BIT);
    {
        let entry = ctx.framebuffers.get(&fbo).expect("fbo");
        assert!(!entry.target.is_depth_deferred());
        assert!(entry.target.is_stencil_deferred());
        assert_eq!(
            entry.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT,
            FBO_STENCIL_DIRTY_BIT
        );
    }
    let depth_bytes = &ctx
        .renderbuffers
        .get(&depth_stencil)
        .expect("depth-stencil rb")
        .data;
    assert_eq!(
        f32::from_le_bytes(depth_bytes[0..4].try_into().unwrap()),
        0.25
    );
    // The stencil plane stayed deferred and dirty until its own bit synced.
    {
        let entry = ctx.framebuffers.get(&fbo).expect("fbo");
        assert!(entry.target.is_stencil_deferred());
        assert_eq!(
            entry.fbo_dirty_mask & FBO_STENCIL_DIRTY_BIT,
            FBO_STENCIL_DIRTY_BIT
        );
    }
    ctx.sync_fbo_mask(fbo, FBO_STENCIL_DIRTY_BIT);
    {
        let entry = ctx.framebuffers.get(&fbo).expect("fbo");
        assert!(!entry.target.is_depth_deferred());
        assert!(!entry.target.is_stencil_deferred());
        assert_eq!(
            entry.fbo_dirty_mask & (FBO_DEPTH_DIRTY_BIT | FBO_STENCIL_DIRTY_BIT),
            0
        );
    }
    let depth_bytes = &ctx
        .renderbuffers
        .get(&depth_stencil)
        .expect("depth-stencil rb")
        .data;
    assert_eq!(
        f32::from_le_bytes(depth_bytes[0..4].try_into().unwrap()),
        0.25,
        "the depth-stencil store keeps depth bytes"
    );
}

/// A display-capped readback prices the logical resample buffer and the packed result
/// against the budget before either allocates, so a huge request commits no memory.
#[test]
fn display_capped_read_pixels_rejects_over_budget_before_allocating() {
    let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 1024 * 1024);
    ctx.set_quality(GlQuality::balanced());
    ctx.set_display_size(1, 1);
    ctx.resize(4096, 4096)
        .expect("a display-capped resize keeps a 1x1 backing");
    assert_eq!(
        (ctx.default_target.width, ctx.default_target.height),
        (1, 1)
    );
    let used = ctx.memory_used_bytes();

    // 4096 x 4096 x 4 B = 64 MB logical against a 1 MiB budget, from a 1x1 backing read.
    let bytes = ctx.read_pixels(0, 0, 4096, 4096);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert!(
        bytes.is_empty(),
        "an over-budget capped read returns nothing"
    );
    assert_eq!(
        ctx.memory_used_bytes(),
        used,
        "a rejected read retains no buffer"
    );

    // A request whose logical size overflows `usize` must be rejected, not abort.
    let bytes = ctx.read_pixels(0, 0, i32::MAX, i32::MAX);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert!(bytes.is_empty());

    // Negative control: a request that fits the budget still returns the logical size.
    let bytes = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(bytes.len(), 8 * 8 * 4);
}

/// `clearBufferfv(COLOR, slot, …)` indexes `drawBuffers`, and a `NONE` slot clears nothing.
#[test]
fn clear_bufferfv_clears_the_draw_buffer_slot() {
    let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
    ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

    let first = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, first);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let second = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, second);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        first,
        0,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT1,
        constants::TEXTURE_2D,
        second,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    // Reordered draw buffers are invalid; ascending slots address their attachments.
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT1, constants::COLOR_ATTACHMENT0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    ctx.clear_bufferfv(constants::COLOR, 1, &[0.0, 1.0, 0.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.sync_framebuffer(fbo);
    let center = (2 * 4 + 2) * 4;
    let (_, _, attached0) = ctx
        .textures
        .get(&first)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("attachment 0");
    assert_eq!(&attached0[center..center + 4], &[0, 0, 0, 0]);
    let (_, _, attached1) = ctx
        .textures
        .get(&second)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("attachment 1");
    assert_eq!(&attached1[center..center + 4], &[0, 255, 0, 255]);

    // A `NONE` slot clears nothing and raises no error.
    ctx.draw_buffers(&[constants::NONE, constants::COLOR_ATTACHMENT1]);
    ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 0.0, 1.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.sync_framebuffer(fbo);
    let (_, _, attached1) = ctx
        .textures
        .get(&second)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("attachment 1");
    assert_eq!(
        &attached1[center..center + 4],
        &[0, 255, 0, 255],
        "a NONE slot is a no-op"
    );

    // Negative controls: an out-of-range slot and an indexed depth clear are INVALID_VALUE.
    ctx.clear_bufferfv(constants::COLOR, 4, &[0.0, 0.0, 1.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.clear_bufferfv(constants::DEPTH, 1, &[1.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

/// `readBuffer(NONE)` makes every read path raise `INVALID_OPERATION`.
#[test]
fn read_buffer_none_rejects_every_read_path() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    // Negative control: the unset read buffer still reads the back plane.
    assert_eq!(ctx.read_pixels(0, 0, 1, 1).len(), 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.read_buffer(constants::NONE);
    assert!(ctx.read_pixels(0, 0, 1, 1).is_empty());
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGBA8, 0, 0, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 0, 0, 0, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        0,
        0,
        4,
        4,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    // A depth-only blit does not touch the color read buffer; use a distinct destination.
    let depth_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth_rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
    let dst_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst_fbo);
    ctx.framebuffer_renderbuffer(
        constants::DRAW_FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth_rb,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        0,
        0,
        4,
        4,
        constants::DEPTH_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Negative control: `readBuffer(BACK)` restores the default plane.
    ctx.read_buffer(constants::BACK);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1).len(), 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `framebufferTexture2D` rejects a negative level and a texture/target mismatch.
#[test]
fn framebuffer_texture_2d_validates_level_and_target() {
    let mut ctx = context(GlApi::WebGl2);
    let flat = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, flat);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);

    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        flat,
        -1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert!(
        ctx.framebuffers
            .get(&fbo)
            .is_some_and(|fbo| fbo.colors[0].is_none()),
        "a rejected level must not attach"
    );

    // Negative control: level 0 attaches and completes.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        flat,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    // A cube texture cannot be attached through `TEXTURE_2D`.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        cube,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    // Negative control: the matching cube face is accepted.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        cube,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `generateMipmap` caps the chain at the `texStorage` level count and needs level 0.
#[test]
fn generate_mipmap_honors_immutable_levels_and_level_zero() {
    let mut ctx = context(GlApi::WebGl2);
    let single = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, single);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 256, 256);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let base = ctx.textures.get(&single).expect("texture").byte_size();
    assert_eq!(base, 256 * 256 * 4);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&single).expect("texture");
    assert_eq!(
        texture.mip_count(),
        1,
        "texStorage2D(levels = 1) fixes one level"
    );
    assert_eq!(texture.byte_size(), base, "no sub-level was allocated");
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // Negative control: four immutable levels cap the generated chain at four.
    let four = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, four);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 4, constants::RGBA8, 256, 256);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&four).expect("texture");
    assert_eq!(texture.mip_count(), 4);
    assert_eq!(
        texture.byte_size(),
        (256 * 256 + 128 * 128 + 64 * 64 + 32 * 32) * 4
    );

    // A texture with no level 0, and an empty level 0, are INVALID_OPERATION.
    let empty = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, empty);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        0,
        0,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

/// `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT` are 3D state and do not reach 2D uploads.
#[test]
fn unpack_image_state_is_ignored_on_a_2d_upload() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.pixel_storei(constants::UNPACK_SKIP_IMAGES, 1);
    ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, 8);
    let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i % 251) as u8).collect();
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (w, h, stored) = ctx
        .textures
        .get(&tex)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("level 0");
    assert_eq!((w, h), (4, 4));
    assert_eq!(stored, pixels, "the 2D upload keeps its pixels");

    // `texSubImage2D` ignores the same state.
    let patch = [9u8; 2 * 2 * 4];
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        1,
        1,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &patch,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, stored) = ctx
        .textures
        .get(&tex)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("level 0");
    assert_eq!(&stored[(4 + 1) * 4..(4 + 1) * 4 + 4], &[9, 9, 9, 9]);

    // Negative control: `texImage3D` still honors them, so a 4x4 image is too short.
    let volume = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, volume);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        4,
        4,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

/// Back-face stencil state must reach a back-facing triangle, not only the front face.
#[test]
fn stencil_ops_separate_drive_each_face() {
    let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
    let color = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, color);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let stencil = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, stencil);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::STENCIL_INDEX8, 4, 4);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        color,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        stencil,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision highp float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut verts = Vec::new();
    // One CCW (front) and one CW (back) triangle, both covering the whole viewport.
    for (x, y) in [
        (-1.0f32, -1.0f32),
        (3.0, -1.0),
        (-1.0, 3.0),
        (-1.0, -1.0),
        (-1.0, 3.0),
        (3.0, -1.0),
    ] {
        verts.extend_from_slice(&x.to_le_bytes());
        verts.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.viewport(0, 0, 4, 4);
    ctx.enable(constants::STENCIL_TEST);
    ctx.stencil_func(constants::ALWAYS, 0, 0xFF);
    ctx.stencil_mask(0xFF);
    ctx.color_mask(false, false, false, false);
    ctx.clear_stencil(0);
    ctx.clear(constants::STENCIL_BUFFER_BIT);

    ctx.stencil_op_separate(
        constants::FRONT,
        constants::KEEP,
        constants::KEEP,
        constants::INCR,
    );
    ctx.stencil_op_separate(
        constants::BACK,
        constants::KEEP,
        constants::KEEP,
        constants::DECR,
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
    ctx.sync_framebuffer(fbo);
    assert_eq!(
        ctx.renderbuffers[&stencil].data[5], 0,
        "front INCR then back DECR"
    );

    // Negative control: one shared op increments twice, proving both faces drew.
    ctx.clear_stencil(0);
    ctx.clear(constants::STENCIL_BUFFER_BIT);
    ctx.stencil_op_separate(
        constants::BACK,
        constants::KEEP,
        constants::KEEP,
        constants::INCR,
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
    ctx.sync_framebuffer(fbo);
    assert_eq!(
        ctx.renderbuffers[&stencil].data[5], 2,
        "both faces incremented"
    );
}

/// `bindBufferRange` starts the block at its byte offset and validates the range.
#[test]
fn bind_buffer_range_slices_the_block_offset() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
    );
    let ubo = ctx.create_buffer();
    let block = ctx.get_uniform_block_index(prog, "Block");
    let alignment = match ctx.get_parameter(constants::UNIFORM_BUFFER_OFFSET_ALIGNMENT) {
        ParameterValue::Int(value) => value as usize,
        other => panic!("unexpected alignment {other:?}"),
    };
    let mut data = vec![0u8; alignment];
    data.extend(rgba_bytes([0.0, 1.0, 0.0, 1.0]));
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, alignment, 16);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform_block_binding(prog, block, 0);
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let off = fs_offset_of(&ctx, prog, "tint");
    let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(
        &fs[off..off + 4],
        &[0.0, 1.0, 0.0, 1.0],
        "the range starts at the bound alignment offset"
    );

    // A range past the end is accepted at bind time; an undersized range fails at draw.
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, alignment, 32);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, alignment, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative controls: an unaligned offset and a zero size are INVALID_VALUE.
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 16, 16);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 0, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

/// `getShaderParameter(SHADER_TYPE)` and `getProgramParameter(ATTACHED_SHADERS)`.
#[test]
fn shader_and_program_parameters_report_type_and_attached_count() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    assert_eq!(
        ctx.get_shader_parameter(vs, constants::SHADER_TYPE),
        Some(constants::VERTEX_SHADER as i32)
    );
    assert_eq!(
        ctx.get_shader_parameter(fs, constants::SHADER_TYPE),
        Some(constants::FRAGMENT_SHADER as i32)
    );
    assert_eq!(
        ctx.get_shader_parameter(vs, constants::COMPILE_STATUS),
        Some(0),
        "an uncompiled shader reports COMPILE_STATUS false"
    );
    let prog = ctx.create_program();
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS),
        Some(0)
    );
    ctx.attach_shader(prog, vs);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS),
        Some(1)
    );
    ctx.attach_shader(prog, fs);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS),
        Some(2)
    );
    // Negative control: attaching the same shader twice does not raise the count.
    ctx.attach_shader(prog, vs);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS),
        Some(2)
    );
    ctx.detach_shader(prog, vs);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ATTACHED_SHADERS),
        Some(1)
    );
    assert_eq!(ctx.get_shader_parameter(0, constants::SHADER_TYPE), None);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::SHADER_TYPE),
        None
    );
}

#[test]
fn sampler_cube_shadow_and_2d_array_shadow_compare_depth_per_face_and_layer() {
    let mut ctx = context(GlApi::WebGl2);

    // Cube shadow map: +X face at depth 0.8 (lit for ref 0.5), -X face at depth 0.2 (shadowed).
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    for face in 0..6u32 {
        let depth: f32 = if face == 0 { 0.8 } else { 0.2 };
        let data: Vec<u8> = [depth; 4].iter().flat_map(|d| d.to_le_bytes()).collect();
        ctx.tex_image_2d(
            constants::TEXTURE_CUBE_MAP_POSITIVE_X + face,
            0,
            constants::DEPTH_COMPONENT32F,
            2,
            2,
            constants::DEPTH_COMPONENT,
            constants::FLOAT,
            Some(&data),
        );
    }
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_COMPARE_FUNC,
        constants::LEQUAL as i32,
    );

    // 2D array shadow map: layer 0 at depth 0.8 (lit), layer 1 at depth 0.2 (shadowed).
    let arr = ctx.create_texture();
    ctx.active_texture(constants::TEXTURE1);
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, arr);
    let mut arr_data = Vec::new();
    for &depth in &[0.8f32, 0.2f32] {
        for _ in 0..4 {
            arr_data.extend_from_slice(&depth.to_le_bytes());
        }
    }
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::DEPTH_COMPONENT32F,
        2,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::FLOAT,
        Some(&arr_data),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_COMPARE_FUNC,
        constants::LEQUAL as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let prog = link(
        &mut ctx,
        "#version 300 es\n\
         in vec2 a_pos;\n\
         void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }",
        "#version 300 es\n\
         precision highp float;\n\
         uniform highp samplerCubeShadow u_cube;\n\
         uniform highp sampler2DArrayShadow u_arr;\n\
         out vec4 fragColor;\n\
         void main() {\n\
           float c_lit = texture(u_cube, vec4(1.0, 0.0, 0.0, 0.5));\n\
           float c_shd = texture(u_cube, vec4(-1.0, 0.0, 0.0, 0.5));\n\
           float a_lit = texture(u_arr, vec4(0.5, 0.5, 0.0, 0.5));\n\
           float a_shd = texture(u_arr, vec4(0.5, 0.5, 1.0, 0.5));\n\
           fragColor = vec4(c_lit, c_shd, a_lit, a_shd);\n\
         }",
    );
    ctx.use_program(prog);
    let u_cube = ctx.get_uniform_location(prog, "u_cube");
    let u_arr = ctx.get_uniform_location(prog, "u_arr");
    assert!(u_cube >= 0 && u_arr >= 0);
    ctx.uniform1i(u_cube, 0);
    ctx.uniform1i(u_arr, 1);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let px = ctx.read_pixels(2, 2, 1, 1);
    assert_eq!(px, vec![255, 0, 255, 0]);
}

#[test]
fn copy_tex_image_and_sub_image_mask_channels_by_target_format() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(0.2, 0.4, 0.6, 0.5);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    for (internal, want) in [
        (constants::ALPHA, [0, 0, 0, 128]),
        (constants::LUMINANCE, [51, 51, 51, 255]),
        (constants::LUMINANCE_ALPHA, [51, 51, 51, 128]),
        (constants::RGB, [51, 102, 153, 255]),
        (constants::RGBA, [51, 102, 153, 128]),
    ] {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, internal, 0, 0, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (_, _, rgba) = ctx.textures[&tex].copy_rgba8(0, 0).expect("copied");
        assert_eq!(&rgba[..4], &want, "copyTexImage2D format {internal:#x}");

        ctx.clear_color(0.8, 0.6, 0.4, 0.25);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let (_, _, sub) = ctx.textures[&tex].copy_rgba8(0, 0).expect("sub copied");
        let sub_want = match internal {
            constants::ALPHA => [0, 0, 0, 64],
            constants::LUMINANCE => [204, 204, 204, 255],
            constants::LUMINANCE_ALPHA => [204, 204, 204, 64],
            constants::RGB => [204, 153, 102, 255],
            _ => [204, 153, 102, 64],
        };
        assert_eq!(&sub[..4], &sub_want, "copyTexSubImage2D {internal:#x}");
        ctx.clear_color(0.2, 0.4, 0.6, 0.5);
        ctx.clear(constants::COLOR_BUFFER_BIT);
    }
}

#[test]
fn tex_storage_and_sub_image_validate_dimensions_immutability_and_cubemaps() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);

    // Undefined level is INVALID_OPERATION; a 0x0 defined level rejects non-zero sub-updates.
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        0,
        0,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Zero dimensions in texStorage2D/3D and non-square cube maps are INVALID_VALUE.
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 0, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_storage_2d(constants::TEXTURE_CUBE_MAP, 1, constants::RGBA8, 4, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_storage_3d(constants::TEXTURE_3D, 1, constants::RGBA8, 0, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Re-specifying an immutable texture is INVALID_OPERATION.
    let imm = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, imm);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Incomplete cube map rejects generateMipmap until all 6 square faces match.
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.generate_mipmap(constants::TEXTURE_CUBE_MAP);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    for face in 1..6u32 {
        ctx.tex_image_2d(
            constants::TEXTURE_CUBE_MAP_POSITIVE_X + face,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
    }
    ctx.generate_mipmap(constants::TEXTURE_CUBE_MAP);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Compact float and 8-bit integer storage keeps the true per-texel width and round-trips
/// values exactly, while RGBA32F stays at 16 B/texel with full f32 precision.
#[test]
fn compact_formats_store_narrow_texels_and_round_trip_exactly() {
    use crate::texture::TexelData;

    let mut ctx = context(GlApi::WebGl2);

    let r32f_values = [0.1f32, -3.25, 1.0 / 3.0, 1e-30];
    let r32f_bytes: Vec<u8> = r32f_values.iter().flat_map(|v| v.to_le_bytes()).collect();
    let r32f = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, r32f);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R32F,
        4,
        1,
        constants::RED,
        constants::FLOAT,
        Some(&r32f_bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&r32f).expect("r32f texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::R32F));
    assert_eq!(tex.level_bytes(0, 0), 4 * 4, "R32F is 4 B/texel");
    match &tex.test_level(0, 0).expect("r32f level").data {
        TexelData::R32F(d) => {
            let got: Vec<u32> = d.iter().map(|v| v.to_bits()).collect();
            let want: Vec<u32> = r32f_values.iter().map(|v| v.to_bits()).collect();
            assert_eq!(got, want, "R32F f32 bits round-trip");
        }
        other => panic!("expected R32F storage, got {other:?}"),
    }

    let rg32f_values = [0.1f32, 2.5, -1.0 / 3.0, 123.456];
    let rg32f_bytes: Vec<u8> = rg32f_values.iter().flat_map(|v| v.to_le_bytes()).collect();
    let rg32f = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rg32f);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RG32F,
        2,
        1,
        constants::RG,
        constants::FLOAT,
        Some(&rg32f_bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&rg32f).expect("rg32f texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rg32F));
    assert_eq!(tex.level_bytes(0, 0), 2 * 8, "RG32F is 8 B/texel");
    match &tex.test_level(0, 0).expect("rg32f level").data {
        TexelData::Rg32F(d) => {
            let got: Vec<u32> = d.iter().map(|v| v.to_bits()).collect();
            let want: Vec<u32> = rg32f_values.iter().map(|v| v.to_bits()).collect();
            assert_eq!(got, want, "RG32F f32 bits round-trip");
        }
        other => panic!("expected Rg32F storage, got {other:?}"),
    }

    let r8ui = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, r8ui);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R8UI,
        4,
        1,
        constants::RED_INTEGER,
        constants::UNSIGNED_BYTE,
        Some(&[0, 7, 128, 255]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&r8ui).expect("r8ui texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::R8Ui));
    assert_eq!(tex.level_bytes(0, 0), 4 * 16, "R8UI is 16 B/texel");
    assert!(matches!(
        tex.test_level(0, 0).expect("r8ui level").data,
        TexelData::F32(_)
    ));
    let mut out = vec![0.0f32; 4 * 4];
    assert!(tex.copy_level_rgba32f(0, 0, &mut out));
    for (i, value) in [0u32, 7, 128, 255].into_iter().enumerate() {
        let got: Vec<u32> = out[i * 4..i * 4 + 4].iter().map(|v| v.to_bits()).collect();
        assert_eq!(got, vec![value, 0, 0, 1], "R8UI texel {i}");
    }

    let rgba8ui = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgba8ui);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8UI,
        2,
        1,
        constants::RGBA_INTEGER,
        constants::UNSIGNED_BYTE,
        Some(&[10, 20, 30, 40, 255, 0, 128, 1]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&rgba8ui).expect("rgba8ui texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba8Ui));
    assert_eq!(tex.level_bytes(0, 0), 2 * 16, "RGBA8UI is 16 B/texel");
    assert!(matches!(
        tex.test_level(0, 0).expect("rgba8ui level").data,
        TexelData::F32(_)
    ));
    let mut out = vec![0.0f32; 2 * 4];
    assert!(tex.copy_level_rgba32f(0, 0, &mut out));
    let got: Vec<u32> = out.iter().map(|v| v.to_bits()).collect();
    assert_eq!(got, vec![10, 20, 30, 40, 255, 0, 128, 1]);

    for internal in [constants::R11F_G11F_B10F, constants::RGB9_E5] {
        let tex_id = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex_id);
        let pixels = [0.5f32, 0.25, 0.125, 1.0, 0.0, 2.0];
        let bytes: Vec<u8> = pixels.iter().flat_map(|v| v.to_le_bytes()).collect();
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            internal,
            2,
            1,
            constants::RGB,
            constants::FLOAT,
            Some(&bytes),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.textures.get(&tex_id).expect("packed HDR texture");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba16F));
        assert_eq!(tex.level_bytes(0, 0), 2 * 8, "{internal:#x} is 8 B/texel");
        assert!(matches!(
            tex.test_level(0, 0).expect("packed HDR level").data,
            TexelData::F16(_)
        ));
    }

    let rgb10_a2 = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgb10_a2);
    let bytes = 0xAAAA_AAAAu32.to_le_bytes();
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGB10_A2,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_INT_2_10_10_10_REV,
        Some(&bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&rgb10_a2).expect("rgb10_a2 texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert_eq!(tex.level_bytes(0, 0), 8, "RGB10_A2 is 8 B/texel");

    // Negative control: RGBA32F keeps 16 B/texel F32 storage and full 32-bit precision.
    let precise = 1.0f32 + f32::EPSILON;
    let rgba32f_values = [precise, -0.0f32, f32::from_bits(0x3f00_0001), 1.0];
    let rgba32f_bytes: Vec<u8> = rgba32f_values
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let rgba32f = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgba32f);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32F,
        1,
        1,
        constants::RGBA,
        constants::FLOAT,
        Some(&rgba32f_bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let tex = ctx.textures.get(&rgba32f).expect("rgba32f texture");
    assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
    assert_eq!(tex.level_bytes(0, 0), 16, "RGBA32F is 16 B/texel");
    match &tex.test_level(0, 0).expect("rgba32f level").data {
        TexelData::F32(d) => {
            let got: Vec<u32> = d.iter().map(|v| v.to_bits()).collect();
            let want: Vec<u32> = rgba32f_values.iter().map(|v| v.to_bits()).collect();
            assert_eq!(got, want, "RGBA32F keeps full 32-bit precision");
        }
        other => panic!("expected F32 storage, got {other:?}"),
    }
}

#[test]
fn gl_default_texture_state_and_tex_parameter_api_rules() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::NEAREST_MIPMAP_LINEAR as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let sampler = ctx.create_sampler();
    assert_eq!(
        ctx.samplers.get(&sampler).expect("sampler").mip_filter,
        MipFilterMode::Linear
    );

    // WebGL 2 allows TEXTURE_WRAP_R on TEXTURE_2D and reports immutability state.
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_R,
        constants::CLAMP_TO_EDGE as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_WRAP_R),
        ParameterValue::Int(constants::CLAMP_TO_EDGE as i32)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_IMMUTABLE_FORMAT),
        ParameterValue::Bool(false)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_IMMUTABLE_LEVELS),
        ParameterValue::Int(0)
    );

    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 3, constants::RGBA8, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_IMMUTABLE_FORMAT),
        ParameterValue::Bool(true)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_IMMUTABLE_LEVELS),
        ParameterValue::Int(3)
    );

    // Read-only pnames are rejected through both parameter entry points.
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_IMMUTABLE_FORMAT,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_IMMUTABLE_LEVELS,
        0.0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    // WebGL 1 rejects WebGL 2-only pnames, including float LOD and wrap R queries.
    let mut gl1 = context(GlApi::WebGl1);
    let tex1 = gl1.create_texture();
    gl1.bind_texture(constants::TEXTURE_2D, tex1);
    assert_eq!(
        gl1.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::NEAREST_MIPMAP_LINEAR as i32)
    );
    assert_eq!(gl1.get_error(), constants::NO_ERROR);
    for pname in [
        constants::TEXTURE_WRAP_R,
        constants::TEXTURE_BASE_LEVEL,
        constants::TEXTURE_MAX_LEVEL,
        constants::TEXTURE_MIN_LOD,
        constants::TEXTURE_MAX_LOD,
        constants::TEXTURE_COMPARE_MODE,
        constants::TEXTURE_COMPARE_FUNC,
        constants::TEXTURE_IMMUTABLE_FORMAT,
        constants::TEXTURE_IMMUTABLE_LEVELS,
    ] {
        gl1.tex_parameteri(constants::TEXTURE_2D, pname, constants::REPEAT as i32);
        assert_eq!(gl1.get_error(), constants::INVALID_ENUM, "set {pname:#x}");
        assert_eq!(
            gl1.get_tex_parameter(constants::TEXTURE_2D, pname),
            ParameterValue::Unsupported,
            "get {pname:#x}"
        );
        assert_eq!(gl1.get_error(), constants::INVALID_ENUM, "query {pname:#x}");
    }
    gl1.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MIN_LOD, 0.0);
    assert_eq!(gl1.get_error(), constants::INVALID_ENUM);
    // Negative control: WebGL 1 still accepts its own wrap parameters.
    gl1.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_T,
        constants::CLAMP_TO_EDGE as i32,
    );
    assert_eq!(gl1.get_error(), constants::NO_ERROR);
}

#[test]
fn generate_mipmap_honors_base_and_max_levels_and_preserves_other_levels() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let red = [255u8, 0, 0, 255].repeat(8 * 8);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&red),
    );
    let green = [0u8, 255, 0, 255].repeat(4 * 4);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&green),
    );
    let blue = [0u8, 0, 255, 255].repeat(2 * 2);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        2,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&blue),
    );
    let yellow = [255u8, 255, 0, 255];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        3,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&yellow),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 1);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 2);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(texture.level_dims(0, 0), Some((8, 8)));
    assert_eq!(texture.level_dims(0, 1), Some((4, 4)));
    assert_eq!(texture.level_dims(0, 2), Some((2, 2)));
    assert_eq!(texture.level_dims(0, 3), Some((1, 1)));
    let red_px = texture.copy_rgba8(0, 0).expect("level 0").2;
    assert_eq!(&red_px[..4], &[255, 0, 0, 255], "level 0 is preserved");
    let level2 = texture.copy_rgba8(0, 2).expect("level 2").2;
    assert!(
        level2.chunks_exact(4).all(|px| px == [0, 255, 0, 255]),
        "level 2 is derived from base level 1"
    );
    let level3 = texture.copy_rgba8(0, 3).expect("level 3").2;
    assert_eq!(&level3[..4], &[255, 255, 0, 255], "level 3 is preserved");

    // Negative control: base above max is INVALID_OPERATION and changes nothing.
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 2);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 1);
    let before = ctx.textures.get(&tex).expect("texture").byte_size();
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.textures.get(&tex).expect("texture").byte_size(), before);
}

#[test]
fn generate_mipmap_rejects_unrenderable_formats_but_allows_srgb8_alpha8() {
    let mut ctx = context(GlApi::WebGl2);
    for (internal, format, ty) in [
        (
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH_COMPONENT,
            constants::FLOAT,
        ),
        (
            constants::R8UI,
            constants::RED_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (constants::SRGB8, constants::RGB, constants::UNSIGNED_BYTE),
    ] {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 4, 4, format, ty, None);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {internal:#x}");
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_OPERATION,
            "generate {internal:#x}"
        );
    }
    let srgb = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, srgb);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB8_ALPHA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.textures.get(&srgb).expect("texture").mip_count(), 3);
}

#[test]
fn tex_dimension_limits_and_storage_level_errors() {
    let mut ctx = context(GlApi::WebGl2);
    let max = ctx.max_allocatable_side();
    let max_levels = (u32::BITS - max.leading_zeros()) as i32;
    assert!(ctx.validate_tex_dims(TextureTarget::Tex2D, max_levels - 1, 1, 1, 1));
    assert!(!ctx.validate_tex_dims(TextureTarget::Tex2D, max_levels, 1, 1, 1));
    assert!(ctx.validate_tex_dims(TextureTarget::Tex2D, 1, (max >> 1) as i32, 1, 1));
    assert!(!ctx.validate_tex_dims(TextureTarget::Tex2D, 1, (max >> 1) as i32 + 1, 1, 1));
    assert!(!ctx.validate_tex_dims(TextureTarget::CubeMap, 0, 4, 2, 1));
    assert!(ctx.validate_tex_dims(TextureTarget::CubeMap, 0, 4, 4, 1));
    assert!(!ctx.validate_tex_dims(
        TextureTarget::Tex2DArray,
        0,
        4,
        4,
        MAX_ARRAY_TEXTURE_LAYERS as i32 + 1
    ));
    assert!(ctx.validate_tex_dims(
        TextureTarget::Tex2DArray,
        0,
        4,
        4,
        MAX_ARRAY_TEXTURE_LAYERS as i32
    ));
    assert!(!ctx.validate_tex_dims(TextureTarget::Tex2D, -1, 1, 1, 1));

    // Public upload entry points map validation failures to INVALID_VALUE.
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        max_levels,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        (max >> 1) as i32 + 1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        constants::RGBA8,
        4,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // WebGL 1 rejects non-power-of-two dimensions above level 0.
    let gl1 = context(GlApi::WebGl1);
    assert!(!gl1.validate_tex_dims(TextureTarget::Tex2D, 1, 3, 2, 1));
    assert!(gl1.validate_tex_dims(TextureTarget::Tex2D, 1, 2, 2, 1));
    assert!(gl1.validate_tex_dims(TextureTarget::Tex2D, 0, 3, 2, 1));
    let mut gl1 = context(GlApi::WebGl1);
    let npot = gl1.create_texture();
    gl1.bind_texture(constants::TEXTURE_2D, npot);
    gl1.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        4,
        3,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(gl1.get_error(), constants::INVALID_VALUE);

    // texStorage2D too many levels is INVALID_OPERATION; oversize dimensions INVALID_VALUE.
    let stored = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, stored);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 4, constants::RGBA8, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 3, constants::RGBA8, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let oversize = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, oversize);
    ctx.tex_storage_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        max as i32 + 1,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
    ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 5, constants::RGBA8, 8, 8, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn unpack_bounds_reject_overflowing_skips() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let pixels = vec![0u8; 4 * 4 * 4];
    ctx.pixel_storei(constants::UNPACK_ROW_LENGTH, 4);
    ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, 3);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    // Negative control: skip_pixels + width == row_length is accepted.
    ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, 2);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    // Null uploads ignore unpack parameter constraints.
    ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, 8);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // 3D uploads also bound skip_rows + height by the effective image height.
    ctx.pixel_storei(constants::UNPACK_ROW_LENGTH, 0);
    ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, 0);
    ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, 2);
    ctx.pixel_storei(constants::UNPACK_SKIP_ROWS, 1);
    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    let volume = vec![0u8; 4 * 4 * 4 * 4];
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&volume),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.pixel_storei(constants::UNPACK_SKIP_ROWS, 0);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&volume),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A 2D upload allows skip_rows greater than the upload height.
    ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, 0);
    ctx.pixel_storei(constants::UNPACK_SKIP_ROWS, 3);
    let flat = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, flat);
    let flat_data = vec![1u8; 16];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&flat_data),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn max_3d_texture_size_meets_webgl2_minimum_and_uploads_256x256x2() {
    let mut ctx = context(GlApi::WebGl2);
    let ParameterValue::Int(max) = ctx.get_parameter(constants::MAX_3D_TEXTURE_SIZE) else {
        panic!("MAX_3D_TEXTURE_SIZE must be an integer");
    };
    assert!(max >= 256, "MAX_3D_TEXTURE_SIZE must be >= 256, got {max}");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        256,
        256,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("3d texture");
    assert_eq!(texture.level_dims(0, 0), Some((256, 256)));
    assert_eq!(texture.level_depth(0, 0), 2);

    // The advertised minimum is a format limit, so a 256^3 volume still OOMs safely.
    let huge = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, huge);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        256,
        256,
        256,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
}

#[test]
fn max_3d_texture_size_allows_257x257x1_upload() {
    let mut ctx = context(GlApi::WebGl2);
    let ParameterValue::Int(max) = ctx.get_parameter(constants::MAX_3D_TEXTURE_SIZE) else {
        panic!("MAX_3D_TEXTURE_SIZE must be an integer");
    };
    assert!(max >= 512, "MAX_3D_TEXTURE_SIZE must be >= 512, got {max}");

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        257,
        257,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("3d texture");
    assert_eq!(texture.level_dims(0, 0), Some((257, 257)));
    assert_eq!(texture.level_depth(0, 0), 1);

    // Negative control: one pixel past the advertised limit is still INVALID_VALUE.
    let over = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, over);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        max + 1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn tex_image_3d_short_buffer_returns_invalid_operation_before_oom() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    let short = vec![0u8; 256 * 256 * 4];
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        256,
        256,
        256,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&short),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: null data still hits the OOM budget for the same oversized volume.
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        256,
        256,
        256,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);

    // Negative control: a buffer covering the smaller non-OOM upload succeeds.
    let enough = vec![0u8; 256 * 256 * 4 * 4];
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        256,
        256,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&enough),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn tex_image_3d_client_array_rejects_flip_y_and_premultiply_alpha_while_dom_allows() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    let pixels = [200u8, 100, 50, 128];

    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 0);

    ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 1);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &pixels,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // DOM uploads honor flip_y and premultiply_alpha through the tight unpack path.
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
    ctx.tex_image_3d_from_rgba8(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
        1,
        &pixels,
        false,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_3d_from_rgba8(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
        1,
        &pixels,
        false,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 0);
    ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);
}

#[test]
fn webgl2_tex_image_invalid_internalformat_returns_invalid_value() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    for internal in [
        0x822a,
        constants::RED,
        constants::RG,
        constants::DEPTH_COMPONENT,
        constants::DEPTH_STENCIL,
    ] {
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            internal,
            2,
            2,
            constants::RED,
            constants::UNSIGNED_SHORT,
            None,
        );
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_VALUE,
            "internalformat {internal:#x}"
        );
    }
    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RED,
        2,
        2,
        2,
        constants::RED,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Negative controls: a valid combination succeeds and a bad `format` stays INVALID_ENUM.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RG8,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn copy_tex_sub_image_2d_rejects_rgb565_to_rgba_and_allows_rgba_to_rgba() {
    let mut ctx = context(GlApi::WebGl2);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGB565, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let read_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, read_fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: an RGBA8 read target copies into an RGBA8 destination.
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn pbo_tex_image_and_sub_image_2d_and_3d_upload_and_validate_errors() {
    let mut ctx = context(GlApi::WebGl2);
    let pbo = ctx.create_buffer();
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, pbo);
    let mut bytes = vec![0u8; 4];
    bytes.extend_from_slice(&[
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ]);
    ctx.buffer_data(constants::PIXEL_UNPACK_BUFFER, &bytes);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // texImage2D from offset 4 loads the four texels after the padding.
    let tex2d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex2d);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut rgba = vec![0.0f32; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&tex2d)
        .expect("2d texture")
        .copy_level_rgba32f(0, 0, &mut rgba));
    assert_eq!(&rgba[0..4], &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(&rgba[12..16], &[1.0, 1.0, 1.0, 1.0]);

    // texSubImage2D patches one texel at offset 12.
    ctx.tex_sub_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        1,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        12,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut patched = vec![0.0f32; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&tex2d)
        .expect("2d texture")
        .copy_level_rgba32f(0, 0, &mut patched));
    assert_eq!(&patched[4..8], &[0.0, 0.0, 1.0, 1.0]);

    // 3D uploads and sub-uploads share the PBO path.
    let tex3d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex3d);
    ctx.tex_image_3d_pbo(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture3d = ctx.textures.get(&tex3d).expect("3d texture");
    assert_eq!(texture3d.level_dims(0, 0), Some((2, 1)));
    assert_eq!(texture3d.level_depth(0, 0), 1);
    let mut layer = vec![0.0f32; 2 * 4];
    assert!(texture3d.copy_level_rgba32f(0, 0, &mut layer));
    assert_eq!(&layer[0..4], &[1.0, 0.0, 0.0, 1.0]);

    ctx.tex_sub_image_3d_pbo(
        constants::TEXTURE_3D,
        0,
        1,
        0,
        0,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        12,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut patched3d = vec![0.0f32; 2 * 4];
    assert!(ctx
        .textures
        .get(&tex3d)
        .expect("3d texture")
        .copy_level_rgba32f(0, 0, &mut patched3d));
    assert_eq!(&patched3d[4..8], &[0.0, 0.0, 1.0, 1.0]);

    // Unpack parameters that rewrite pixels reject PBO uploads.
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 0);
    ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 1);
    ctx.tex_sub_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);

    // A negative offset is INVALID_VALUE; an out-of-range or short PBO is INVALID_OPERATION.
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        -4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        bytes.len() as i64 + 1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        bytes.len() as i64 - 4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Non-PBO uploads fail while a PBO is bound, then succeed after unbinding.
    let pixels = [1u8; 16];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &pixels,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        2,
        2,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &pixels,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, 0);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&pixels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // PBO uploads without a bound WebGL 2 buffer are INVALID_OPERATION.
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let mut gl1 = context(GlApi::WebGl1);
    let buf1 = gl1.create_buffer();
    gl1.bind_buffer(constants::PIXEL_UNPACK_BUFFER, buf1);
    gl1.buffer_data(constants::PIXEL_UNPACK_BUFFER, &bytes);
    let tex1 = gl1.create_texture();
    gl1.bind_texture(constants::TEXTURE_2D, tex1);
    gl1.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        0,
    );
    assert_eq!(gl1.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn texture_size_2d_and_3d_honor_non_zero_base_level() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 4, constants::RGBA8, 31, 17);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.textures[&tex].size_at_lod(1), (15.0, 8.0));
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 1);
    assert_eq!(ctx.textures[&tex].size_at_lod(0), (15.0, 8.0));
    assert_eq!(ctx.textures[&tex].size_at_lod(1), (7.0, 4.0));
    assert_eq!(ctx.textures[&tex].size_at_lod(2), (3.0, 2.0));

    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_storage_3d(constants::TEXTURE_3D, 4, constants::RGBA8, 32, 16, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    {
        let texture = ctx.textures.get(&vol).expect("volume");
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, texture, SamplerState::default()));
        assert_eq!(bound.texture_size_3d(0, 1), (16, 8, 4));
    }
    ctx.tex_parameteri(constants::TEXTURE_3D, constants::TEXTURE_BASE_LEVEL, 1);
    let texture = ctx.textures.get(&vol).expect("volume");
    let mut bound = BoundSamplers::new();
    assert!(bound.bind(0, texture, SamplerState::default()));
    assert_eq!(bound.texture_size_3d(0, 0), (16, 8, 4));
    assert_eq!(bound.texture_size_3d(0, 1), (8, 4, 2));
    assert_eq!(bound.texture_size_3d(0, 2), (4, 2, 1));
}

#[test]
fn generate_mipmap_gates_float_formats_on_extensions() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32F,
        4,
        4,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.enable_extension("oes_texture_float_linear");
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(ctx.textures[&tex].mip_count() > 1);

    let mut plain = context(GlApi::WebGl2);
    let half = plain.create_texture();
    plain.bind_texture(constants::TEXTURE_2D, half);
    plain.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        4,
        4,
        constants::RGBA,
        constants::HALF_FLOAT,
        None,
    );
    assert_eq!(plain.get_error(), constants::NO_ERROR);
    plain.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(plain.get_error(), constants::INVALID_OPERATION);
    plain.enable_extension("EXT_color_buffer_float");
    plain.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(plain.get_error(), constants::NO_ERROR);
    assert!(plain.textures[&half].mip_count() > 1);
}

#[test]
fn copy_tex_sub_image_2d_and_3d_preserve_out_of_bounds_texels() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let source = [255u8, 0, 0, 255];
    let fill = [136u8; 2 * 2 * 4];

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&fill),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, -2, -2, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, pixels) = ctx.textures[&tex].copy_rgba8(0, 0).expect("2d");
    assert!(
        pixels.chunks_exact(4).all(|px| px == [136, 136, 136, 136]),
        "2d out-of-bounds copy changed texels"
    );
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, -1, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, pixels) = ctx.textures[&tex].copy_rgba8(0, 0).expect("2d");
    for (index, px) in pixels.chunks_exact(4).enumerate() {
        let want = if index % 2 == 0 {
            [136, 136, 136, 136]
        } else {
            source
        };
        assert_eq!(px, want, "2d pixel {index}");
    }
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 1, 0, -2, -2, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let missing = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, missing);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&fill),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 0, -2, -2, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, pixels) = ctx.textures[&vol].copy_rgba8(0, 0).expect("3d");
    assert!(
        pixels.chunks_exact(4).all(|px| px == [136, 136, 136, 136]),
        "3d out-of-bounds copy changed texels"
    );
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 0, -1, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, pixels) = ctx.textures[&vol].copy_rgba8(0, 0).expect("3d");
    for (index, px) in pixels.chunks_exact(4).enumerate() {
        let want = if index % 2 == 0 {
            [136, 136, 136, 136]
        } else {
            source
        };
        assert_eq!(px, want, "3d pixel {index}");
    }
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 1, -2, -2, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 1, 0, 0, -2, -2, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn balanced_vrs_2x2_skips_small_targets_and_renders_exact_pixels() {
    let render = |quality: GlQuality| {
        let mut ctx = make_context(4, 4, GlApi::WebGl2, true, true, DEFAULT_MAX_MEMORY_BYTES);
        ctx.set_quality(quality);
        let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec4 v_color;\n\
             void main(){v_color = vec4(a_pos * 0.5 + 0.5, 0.25, 1.0);\
             gl_Position = vec4(a_pos, 0.0, 1.0);}",
            "#version 300 es\nprecision highp float;\nin vec4 v_color;\nout vec4 fragColor;\n\
             void main(){vec3 c = v_color.rgb; fragColor = vec4(c * c, 1.0);}",
        );
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 4, 4);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.read_pixels(0, 0, 4, 4)
    };
    let exact = render(GlQuality::exact());
    let balanced = render(GlQuality::balanced());
    assert_eq!(balanced, exact);
    assert_ne!(
        &exact[0..4],
        &exact[4..8],
        "adjacent pixels must be distinct"
    );
}

#[test]
fn tex_image_sub_image_and_storage_validate_formats() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        0x1234,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        &[0, 0, 0],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        2,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        1,
        1,
        1,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        &[0, 0, 0],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Unsized legacy formats are invalid for texStorage and leave the texture mutable.
    let unsized_2d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, unsized_2d);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert!(!ctx.texture_is_immutable(unsized_2d));
    assert!(ctx
        .textures
        .get(&unsized_2d)
        .is_some_and(|t| t.immutable_levels().is_none()));
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(ctx.texture_is_immutable(unsized_2d));

    let unsized_3d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, unsized_3d);
    ctx.tex_storage_3d(constants::TEXTURE_3D, 1, constants::RGB, 2, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert!(!ctx.texture_is_immutable(unsized_3d));
    ctx.tex_storage_3d(constants::TEXTURE_3D, 1, constants::RGBA8, 2, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(ctx.texture_is_immutable(unsized_3d));
}

#[test]
fn webgl1_tex_image_and_sub_image_validate_formats_and_extensions() {
    let mut ctx = context(GlApi::WebGl1);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.enable_extension("OES_texture_float");
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::HALF_FLOAT_OES,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.enable_extension("OES_texture_half_float");
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::HALF_FLOAT_OES,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        &[0, 0, 0],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RED,
        constants::UNSIGNED_BYTE,
        &[0],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_SHORT_4_4_4_4,
        &[0; 2],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[0; 4],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn generate_mipmap_rejects_non_renderable_aliased_formats_and_copies_gl_format() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("OES_texture_float_linear");
    ctx.enable_extension("EXT_color_buffer_float");
    for (internal, format, ty) in [
        (constants::RGB16F, constants::RGB, constants::HALF_FLOAT),
        (constants::RGB32F, constants::RGB, constants::FLOAT),
        (
            constants::RGB9_E5,
            constants::RGB,
            constants::UNSIGNED_INT_5_9_9_9_REV,
        ),
        (constants::SRGB8, constants::RGB, constants::UNSIGNED_BYTE),
        (constants::RGBA8_SNORM, constants::RGBA, constants::BYTE),
    ] {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 4, 4, format, ty, None);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {internal:#x}");
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            constants::LINEAR as i32,
        );
        ctx.generate_mipmap(constants::TEXTURE_2D);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_OPERATION,
            "generateMipmap {internal:#x}"
        );
    }

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(
        texture.level_gl_format(0, 1),
        Some((constants::RGBA8, constants::UNSIGNED_BYTE))
    );
}

#[test]
fn uninitialized_rgb_and_narrow_formats_sample_opaque_alpha() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGB8, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, rgba) = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("stored rgb8");
    assert_eq!(rgba, vec![0, 0, 0, 255]);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\nuniform sampler2D u_tex;\n\
         out vec4 fragColor;\nvoid main(){fragColor=texture(u_tex, v_uv);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let pixel = center_pixel(&mut ctx);
    assert_eq!(pixel[3], 255, "uninitialized RGB8 must sample alpha 1.0");

    let rgba_none = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgba_none);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGB8,
        2,
        2,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, rgba) = ctx
        .textures
        .get(&rgba_none)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("stored rgb8 upload");
    assert!(rgba.chunks_exact(4).all(|px| px[3] == 255));
}

#[test]
fn copy_tex_image_validates_components_and_preserves_integer_values() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    let ok = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, ok);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGBA8, 0, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let bad = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, bad);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGB565, 0, 0, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::R32I, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let read_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, read_fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_buffer_iv(constants::COLOR, 0, &[-85, 0, 0, 0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let int_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, int_tex);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::R32I, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut floats = vec![0.0f32; 4];
    assert!(ctx
        .textures
        .get(&int_tex)
        .expect("integer texture")
        .copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(
        floats.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![(-85i32) as u32, 0, 0, 1]
    );

    let sub_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, sub_tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R32I,
        2,
        1,
        constants::RED_INTEGER,
        constants::INT,
        Some(&[0u8; 8]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear_buffer_iv(constants::COLOR, 0, &[17, 0, 0, 0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 1, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut values = vec![0.0f32; 8];
    assert!(ctx
        .textures
        .get(&sub_tex)
        .expect("sub integer texture")
        .copy_level_rgba32f(0, 0, &mut values));
    assert_eq!(
        values[0..4].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![(-85i32) as u32, 0, 0, 1]
    );
    assert_eq!(
        values[4..8].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![17, 0, 0, 1]
    );

    // The same integer readback works with an R32I texture as the read source.
    let source = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, source);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R32I,
        1,
        1,
        constants::RED_INTEGER,
        constants::INT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let source_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, source_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        source,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_buffer_iv(constants::COLOR, 0, &[-85, 0, 0, 0]);
    let copied = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, copied);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::R32I, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut copied_values = vec![0.0f32; 4];
    assert!(ctx
        .textures
        .get(&copied)
        .expect("copied integer texture")
        .copy_level_rgba32f(0, 0, &mut copied_values));
    assert_eq!(
        copied_values
            .iter()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
        vec![(-85i32) as u32, 0, 0, 1]
    );
}

#[test]
fn copy_tex_image_and_sub_image_reject_feedback_loops() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGBA8, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Copying into a different mip level of the same texture is not a feedback loop.
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 1, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // 3D feedback loop checks the attached layer against the destination layer.
    let vol = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        2,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let vol_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, vol_fbo);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        vol,
        0,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.bind_texture(constants::TEXTURE_3D, vol);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_3D, 0, 0, 0, 1, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn webgl1_extension_gating_rejects_disabled_and_allows_enabled() {
    let mut ctx = context(GlApi::WebGl1);
    assert_eq!(
        ctx.get_parameter(constants::MAX_DRAW_BUFFERS),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_parameter(constants::MAX_COLOR_ATTACHMENTS),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        2.0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        2,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    let none = EnabledExtensions::default();
    assert!(!format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &none,
        constants::RGBA16F,
        false
    ));
    let oes_half = EnabledExtensions {
        oes_texture_half_float: true,
        ..none
    };
    assert!(!format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &oes_half,
        constants::RGBA16F,
        false
    ));
    let oes_float = EnabledExtensions {
        oes_texture_float: true,
        ..none
    };
    assert!(!format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &oes_float,
        constants::RGBA32F,
        false
    ));
    let half = EnabledExtensions {
        ext_color_buffer_half_float: true,
        ..none
    };
    assert!(format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &half,
        constants::RGBA16F,
        false
    ));
    let float = EnabledExtensions {
        ext_color_buffer_float: true,
        ..none
    };
    assert!(format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &float,
        constants::RGBA32F,
        false
    ));
    let all = EnabledExtensions::all();
    assert!(format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &all,
        constants::RGB16F,
        false
    ));

    ctx.enable_extension("WEBGL_draw_buffers");
    assert_eq!(
        ctx.get_parameter(constants::MAX_DRAW_BUFFERS),
        ParameterValue::Int(4)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_extension("EXT_texture_filter_anisotropic");
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(16.0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAX_ANISOTROPY_EXT,
        4.0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(4.0)
    );
    ctx.enable_extension("EXT_sRGB");
    ctx.enable_extension("WEBGL_color_buffer_float");
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Int(constants::LINEAR as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // `WEBGL_depth_texture` accepts only level 0, non-cube, null-data depth uploads.
    let depth_before = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth_before);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT,
        1,
        1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.enable_extension("WEBGL_depth_texture");
    let depth = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::DEPTH_COMPONENT,
        1,
        1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT,
        1,
        1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        Some(&[0u8; 2]),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        &[0u8; 2],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        constants::DEPTH_COMPONENT,
        1,
        1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn copy_tex_image_and_sub_image_masks_float_channels() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_color_buffer_float");
    let cases = [
        (
            constants::RGBA16F,
            constants::R16F,
            [0.25, 0.0, 0.0, 1.0],
            [0.125, 0.0, 0.0, 1.0],
        ),
        (
            constants::RGBA16F,
            constants::RG16F,
            [0.25, 0.5, 0.0, 1.0],
            [0.125, 0.375, 0.0, 1.0],
        ),
        (
            constants::RGBA16F,
            constants::RGB16F,
            [0.25, 0.5, 0.75, 1.0],
            [0.125, 0.375, 0.625, 1.0],
        ),
        (
            constants::RGBA32F,
            constants::RGB32F,
            [0.25, 0.5, 0.75, 1.0],
            [0.125, 0.375, 0.625, 1.0],
        ),
    ];
    for (src_fmt, dst_fmt, full, sub) in cases {
        let src = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, src);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            src_fmt,
            2,
            2,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            src,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(0.25, 0.5, 0.75, 0.5);
        ctx.clear(constants::COLOR_BUFFER_BIT);

        let dst = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, dst);
        ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, dst_fmt, 0, 0, 2, 2);
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "copyTexImage2D into {dst_fmt:#x}"
        );
        let mut values = vec![0.0f32; 16];
        assert!(ctx
            .textures
            .get(&dst)
            .expect("destination texture")
            .copy_level_rgba32f(0, 0, &mut values));
        assert_eq!(
            &values[0..4],
            &full,
            "copyTexImage2D channels for {dst_fmt:#x}"
        );

        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.clear_color(0.125, 0.375, 0.625, 0.25);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_texture(constants::TEXTURE_2D, dst);
        ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "copyTexSubImage2D into {dst_fmt:#x}"
        );
        let mut values = vec![0.0f32; 16];
        assert!(ctx
            .textures
            .get(&dst)
            .expect("destination texture")
            .copy_level_rgba32f(0, 0, &mut values));
        assert_eq!(
            &values[0..4],
            &sub,
            "copyTexSubImage2D channels for {dst_fmt:#x}"
        );
    }
}

#[test]
fn tex_parameterf_rounds_integer_pnames_to_nearest_integer() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);

    // GLES 3.0 rounds float parameters to the nearest integer for integer pnames.
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 1.6);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL),
        ParameterValue::Int(2)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 1.4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL),
        ParameterValue::Int(1)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 7.6);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL),
        ParameterValue::Int(8)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 6.4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL),
        ParameterValue::Int(6)
    );

    // `-0.1` rounds to 0 and succeeds, while `-0.6` rounds to -1 and is rejected.
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 4.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, -0.1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL),
        ParameterValue::Int(0)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 4.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, -0.6);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL),
        ParameterValue::Int(4)
    );
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, -1);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL),
        ParameterValue::Int(6)
    );

    // Negative controls: LOD parameters keep their fractional values, and enum pnames round.
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MIN_LOD, -2.75);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MIN_LOD),
        ParameterValue::Float(-2.75)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_MAX_LOD, 3.25);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_LOD),
        ParameterValue::Float(3.25)
    );
    ctx.tex_parameterf(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_S,
        constants::CLAMP_TO_EDGE as f32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_WRAP_S),
        ParameterValue::Int(constants::CLAMP_TO_EDGE as i32)
    );
    ctx.tex_parameterf(constants::TEXTURE_2D, constants::TEXTURE_WRAP_S, 0.25);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_WRAP_S),
        ParameterValue::Int(constants::CLAMP_TO_EDGE as i32)
    );
}

#[test]
fn unsized_depth_attachments_report_depth_and_stencil_bits() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("WEBGL_depth_texture");

    // Negative control: a color-only FBO reports no depth or stencil bits.
    let color_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, color_fbo);
    let color = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, color);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        color,
        0,
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_BITS),
        ParameterValue::Int(0)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(0)
    );

    // Unsized `DEPTH_COMPONENT` reports at least 16 depth bits and no stencil bits.
    let depth = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        depth,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_BITS),
        ParameterValue::Int(24)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(0)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
        ),
        ParameterValue::Int(24)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE,
        ),
        ParameterValue::Int(0)
    );

    // Unsized `DEPTH_STENCIL` reports 24 depth bits and 8 stencil bits.
    let depth_stencil = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth_stencil);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_STENCIL,
        2,
        2,
        constants::DEPTH_STENCIL,
        constants::UNSIGNED_INT_24_8,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let depth_stencil_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, depth_stencil_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::TEXTURE_2D,
        depth_stencil,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_BITS),
        ParameterValue::Int(24)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(8)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
        ),
        ParameterValue::Int(24)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE,
        ),
        ParameterValue::Int(8)
    );
}
