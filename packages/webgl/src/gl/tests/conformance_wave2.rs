// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focused conformance tests for layer storage, integer blending, buffer targets,
//! draw-time attributes, state queries, extension gating, and readback/blit edges.

use super::*;

fn raw_context(api: GlApi, depth: bool, stencil: bool) -> GlContext {
    GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        api,
        depth,
        stencil,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context")
}

fn attach_renderbuffer(ctx: &mut GlContext, attachment: u32, format: u32) -> u32 {
    let renderbuffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, renderbuffer);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 4, 4);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "storage format {format:#x}"
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        attachment,
        constants::RENDERBUFFER,
        renderbuffer,
    );
    renderbuffer
}

#[test]
fn store_layer_preserves_existing_array_layers_on_growth() {
    let mut texture = Texture::new(TextureTarget::Tex3D);
    let layer0 = vec![
        1.0f32, 2.0, 3.0, 1.0, 4.0, 5.0, 6.0, 1.0, 7.0, 8.0, 9.0, 1.0, 10.0, 11.0, 12.0, 1.0,
    ];
    let layer1 = vec![
        -1.0f32, -2.0, -3.0, 1.0, -4.0, -5.0, -6.0, 1.0, -7.0, -8.0, -9.0, 1.0, -10.0, -11.0,
        -12.0, 1.0,
    ];
    texture.upload_layer_rgba32f_flipped(0, 0, 2, 2, &layer0);
    texture.upload_layer_rgba32f_flipped(0, 1, 2, 2, &layer1);
    let mut read0 = vec![0.0f32; 16];
    let mut read1 = vec![0.0f32; 16];
    assert!(texture.copy_layer_rgba32f_flipped(0, 0, &mut read0));
    assert!(texture.copy_layer_rgba32f_flipped(0, 1, &mut read1));
    assert_eq!(read0, layer0, "growing the level must keep layer 0");
    assert_eq!(read1, layer1, "the new layer receives its own plane");

    // Negative control: a different image size redefines the level and zeroes old data.
    let resized = [0.5f32; 4 * 4];
    texture.upload_layer_rgba32f_flipped(0, 0, 1, 1, &resized[..4]);
    let mut shrunk = vec![0.0f32; 4];
    assert!(texture.copy_layer_rgba32f_flipped(0, 0, &mut shrunk));
    assert_eq!(shrunk, vec![0.5, 0.5, 0.5, 0.5]);
}

#[test]
fn integer_attachments_skip_mrt_blending_and_disable_single_blend() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        in vec2 a_pos;\nvoid main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        layout(location = 1) out vec4 o1;\n\
        layout(location = 2) out ivec4 o2;\n\
        layout(location = 3) out vec4 o3;\n\
        void main(){ o1 = vec4(0.0); o2 = ivec4(0); o3 = vec4(0.0); }";
    let program = link(&mut ctx, vs, fs);
    ctx.use_program(program);
    covering_triangle(&mut ctx);

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let _rb1 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT1, constants::RGBA8);
    let rb2 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT2, constants::RGBA32I);
    let _rb3 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT3, constants::RGBA8);
    ctx.draw_buffers(&[
        constants::NONE,
        constants::COLOR_ATTACHMENT1,
        constants::COLOR_ATTACHMENT2,
        constants::COLOR_ATTACHMENT3,
    ]);
    ctx.clear_buffer_iv(constants::COLOR, 2, &[-1, 2, -3, 4]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.viewport(0, 0, 4, 4);
    ctx.enable(constants::BLEND);
    ctx.blend_equation(constants::MIN);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.sync_framebuffer(fbo);
    let stored = &ctx.renderbuffers.get(&rb2).expect("integer rb").data;
    let first: Vec<f32> = stored
        .chunks_exact(4)
        .take(4)
        .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .collect();
    assert_eq!(
        first,
        vec![0.0, 0.0, 0.0, 0.0],
        "integer attachment must receive the draw value without blending"
    );

    // Single-attachment integer FBOs also force blending off; RGBA8 negative control keeps it.
    let single = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, single);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA32I);
    ctx.enable(constants::BLEND);
    ctx.refresh_draw_state();
    assert!(
        !ctx.draw_state.blend.enabled,
        "integer single attachment disables blend"
    );
    let float_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, float_fbo);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    ctx.enable(constants::BLEND);
    ctx.refresh_draw_state();
    assert!(
        ctx.draw_state.blend.enabled,
        "normalized single attachment keeps blend enabled"
    );
}

#[test]
fn buffer_target_restrictions_reject_element_other_mismatches() {
    let mut ctx = context(GlApi::WebGl2);

    let array_first = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, array_first);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, array_first);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(
        ctx.get_parameter(constants::ARRAY_BUFFER_BINDING),
        ParameterValue::Int(array_first as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::ELEMENT_ARRAY_BUFFER_BINDING),
        ParameterValue::Int(0),
        "a rejected bind leaves the element binding unchanged"
    );

    let element_first = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element_first);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::ARRAY_BUFFER, element_first);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::COPY_READ_BUFFER, element_first);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "copy targets accept an element buffer"
    );
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, element_first);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::UNIFORM_BUFFER, element_first);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let copy_first = ctx.create_buffer();
    ctx.bind_buffer(constants::COPY_READ_BUFFER, copy_first);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, copy_first);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "an element buffer cannot start on a copy target"
    );

    // `bindBufferBase` and `bindBufferRange` obey the same restriction.
    let element = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8; 8]);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, element);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer_range(constants::TRANSFORM_FEEDBACK_BUFFER, 0, element, 0, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let scratch = ctx.create_buffer();
    ctx.bind_buffer(constants::COPY_READ_BUFFER, scratch);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, scratch);
    ctx.buffer_data(constants::COPY_WRITE_BUFFER, &[0u8; 8]);
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, scratch);
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, scratch);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, scratch);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, scratch);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.delete_buffer(scratch);
    assert_eq!(ctx.bound_copy_read_buffer, 0);
    assert_eq!(ctx.bound_copy_write_buffer, 0);
    assert_eq!(ctx.bound_pixel_pack_buffer, 0);
    assert_eq!(ctx.bound_pixel_unpack_buffer, 0);
    assert_eq!(ctx.bound_uniform_buffer, 0);
    assert_eq!(ctx.bound_transform_feedback_buffer, 0);
    assert!(ctx.ubo_bindings[0].is_none());
}

#[test]
fn draw_validates_enabled_buffers_bounds_and_attribute_classes() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        in vec2 a_pos;\n\
        in ivec2 a_i;\n\
        in vec2 a_f;\n\
        void main(){ vec2 p = a_pos + vec2(float(a_i.x), 0.0) * 0.0 + a_f * 0.0;\n\
            gl_Position = vec4(p, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision mediump float;\n\
        out vec4 c;\nvoid main(){ c = vec4(1.0); }";
    let program = link(&mut ctx, vs, fs);
    ctx.use_program(program);
    covering_triangle(&mut ctx);

    // Unreferenced enabled attributes with no buffer still reject the draw.
    ctx.enable_vertex_attrib_array(1);
    ctx.enable_vertex_attrib_array(2);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Generic attributes default to float and must match their shader classes.
    ctx.disable_vertex_attrib_array(1);
    ctx.disable_vertex_attrib_array(2);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_i4i(1, 1, 0, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.vertex_attrib_i4ui(1, 1, 0, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_i4i(1, 1, 0, 0, 0);
    ctx.vertex_attrib_i4i(2, 1, 0, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_4f(2, 0.0, 0.0, 0.0, 1.0);

    // Vertex bounds: the position buffer holds exactly three vertices.
    ctx.draw_arrays(constants::TRIANGLES, 0, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Pointer base types must match the shader input class.
    let signed = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, signed);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 24]);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_i_pointer(1, 2, constants::INT, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.vertex_attrib_i_pointer(1, 2, constants::UNSIGNED_INT, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Instanced attributes validate the accessed instance range too.
    ctx.disable_vertex_attrib_array(1);
    ctx.disable_vertex_attrib_array(2);
    ctx.bind_buffer(constants::ARRAY_BUFFER, signed);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 16]);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.vertex_attrib_divisor(1, 1);
    let instanced_vs = "#version 300 es\nprecision highp float;\n\
        in vec2 a_pos;\nin vec2 a_off;\n\
        void main(){ gl_Position = vec4(a_pos + a_off * 0.0, 0.0, 1.0); }";
    let instanced_fs = "#version 300 es\nprecision mediump float;\n\
        out vec4 c;\nvoid main(){ c = vec4(1.0); }";
    let instanced_program = link(&mut ctx, instanced_vs, instanced_fs);
    ctx.use_program(instanced_program);
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 3, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 3, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn framebuffer_bits_and_buffer_queries_follow_binding() {
    let mut ctx = raw_context(GlApi::WebGl2, true, true);
    for (pname, expected) in [
        (constants::READ_BUFFER, constants::BACK),
        (constants::DRAW_BUFFER0, constants::BACK),
        (constants::DRAW_BUFFER1, constants::NONE),
        (constants::DEPTH_BITS, 24),
        (constants::STENCIL_BITS, 8),
    ] {
        assert_eq!(
            ctx.get_parameter(pname),
            ParameterValue::Int(expected as i32),
            "default pname {pname:#x}"
        );
    }
    assert_eq!(
        ctx.get_parameter(constants::MAX_DRAW_BUFFERS),
        ctx.get_parameter(constants::MAX_COLOR_ATTACHMENTS)
    );

    ctx.read_buffer(constants::NONE);
    assert_eq!(
        ctx.get_parameter(constants::READ_BUFFER),
        ParameterValue::Int(constants::NONE as i32)
    );
    ctx.read_buffer(constants::BACK);

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_BITS),
        ParameterValue::Int(0),
        "color-only FBO has no depth bits"
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(0),
        "color-only FBO has no stencil bits"
    );
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER0),
        ParameterValue::Int(constants::COLOR_ATTACHMENT0 as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER1),
        ParameterValue::Int(constants::NONE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::READ_BUFFER),
        ParameterValue::Int(constants::COLOR_ATTACHMENT0 as i32)
    );

    attach_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT24,
    );
    assert_eq!(
        ctx.get_parameter(constants::DEPTH_BITS),
        ParameterValue::Int(24)
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(0)
    );
    attach_renderbuffer(
        &mut ctx,
        constants::STENCIL_ATTACHMENT,
        constants::DEPTH24_STENCIL8,
    );
    assert_eq!(
        ctx.get_parameter(constants::STENCIL_BITS),
        ParameterValue::Int(8)
    );

    ctx.draw_buffers(&[constants::NONE, constants::COLOR_ATTACHMENT1]);
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER0),
        ParameterValue::Int(constants::NONE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER1),
        ParameterValue::Int(constants::COLOR_ATTACHMENT1 as i32)
    );
    ctx.read_buffer(constants::COLOR_ATTACHMENT0 + MAX_MRT_OUTPUTS as u32);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn extension_gating_controls_renderable_formats_and_program_queries() {
    let mut ctx = raw_context(GlApi::WebGl2, false, false);
    let renderbuffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, renderbuffer);
    for format in [
        constants::RGBA16F,
        constants::R32F,
        constants::R8_SNORM,
        constants::RGB9_E5,
    ] {
        ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 2, 2);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_ENUM,
            "format {format:#x} is gated"
        );
    }
    ctx.enable_extension("EXT_color_buffer_half_float");
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA16F, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::R32F, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::R32F, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_extension("WEBGL_render_shared_exponent");
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGB9_E5, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_extension("EXT_render_snorm");
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::R8_SNORM, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32F,
        2,
        2,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE,
        "float format is enabled by EXT_color_buffer_float"
    );
    let mut plain = raw_context(GlApi::WebGl2, false, false);
    let plain_texture = plain.create_texture();
    plain.bind_texture(constants::TEXTURE_2D, plain_texture);
    plain.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32F,
        2,
        2,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    let plain_fbo = plain.create_framebuffer();
    plain.bind_framebuffer(constants::FRAMEBUFFER, plain_fbo);
    plain.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        plain_texture,
        0,
    );
    assert_eq!(
        plain.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );

    let extensions = plain.get_supported_extensions();
    assert!(!extensions.contains(&"OES_texture_half_float_linear"));
    assert_eq!(plain.create_shader(0x8DD9), 0);
    assert_eq!(plain.get_error(), constants::INVALID_ENUM);
    let program = plain.create_program();
    plain.bind_attrib_location(program, 0, "webgl_a");
    assert_eq!(plain.get_error(), constants::INVALID_OPERATION);
    plain.bind_attrib_location(program, 0, "_webgl_a");
    assert_eq!(plain.get_error(), constants::INVALID_OPERATION);
    plain.bind_attrib_location(program, 0, "gl_a");
    assert_eq!(plain.get_error(), constants::INVALID_OPERATION);
    plain.bind_attrib_location(program, 0, "a_ok");
    assert_eq!(plain.get_error(), constants::NO_ERROR);

    let sampler = plain.create_sampler();
    assert_eq!(
        plain.get_sampler_parameter(sampler, constants::TEXTURE_MIN_FILTER),
        ParameterValue::Int(constants::NEAREST_MIPMAP_LINEAR as i32)
    );
    plain.sampler_parameteri(
        sampler,
        constants::TEXTURE_WRAP_S,
        constants::CLAMP_TO_EDGE as i32,
    );
    plain.sampler_parameteri(
        sampler,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    assert_eq!(
        plain.get_sampler_parameter(sampler, constants::TEXTURE_WRAP_S),
        ParameterValue::Int(constants::CLAMP_TO_EDGE as i32)
    );
    assert_eq!(
        plain.get_sampler_parameter(sampler, constants::TEXTURE_MAG_FILTER),
        ParameterValue::Int(constants::NEAREST as i32)
    );
    plain.sampler_parameteri(sampler, constants::TEXTURE_MAX_ANISOTROPY_EXT, 4);
    assert_eq!(plain.get_error(), constants::INVALID_ENUM);
    plain.enable_extension("EXT_texture_filter_anisotropic");
    plain.sampler_parameteri(sampler, constants::TEXTURE_MAX_ANISOTROPY_EXT, 4);
    assert_eq!(
        plain.get_sampler_parameter(sampler, constants::TEXTURE_MAX_ANISOTROPY_EXT),
        ParameterValue::Float(4.0)
    );

    let mut webgl1 = raw_context(GlApi::WebGl1, false, false);
    let rb1 = webgl1.create_renderbuffer();
    webgl1.bind_renderbuffer(constants::RENDERBUFFER, rb1);
    webgl1.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB8_ALPHA8, 2, 2);
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    webgl1.enable_extension("EXT_sRGB");
    webgl1.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB8_ALPHA8, 2, 2);
    assert_eq!(webgl1.get_error(), constants::NO_ERROR);
    webgl1.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB_ALPHA_EXT, 2, 2);
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
}

#[test]
fn read_pixels_pack_layout_pbo_and_invalid_pack_errors() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.pixel_storei(constants::PACK_ALIGNMENT, 8);
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 1);
    ctx.pixel_storei(constants::PACK_SKIP_PIXELS, 0);
    ctx.pixel_storei(constants::PACK_SKIP_ROWS, 0);

    let mut out = [0xAAu8; 12];
    let written = ctx.read_pixels_into(
        0,
        0,
        1,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &mut out,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(written, 12, "last-row padding is not required");
    assert_eq!(&out[0..4], &[64, 128, 191, 255]);
    assert_eq!(&out[4..8], &[0xAA; 4], "row padding is preserved");
    assert_eq!(&out[8..12], &[64, 128, 191, 255]);

    let mut short = [0xAAu8; 11];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &mut short
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(short, [0xAAu8; 11]);

    // PACK_ROW_LENGTH below width is an invalid pack combination.
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 2);
    ctx.pixel_storei(constants::PACK_ALIGNMENT, 4);
    let bytes = ctx.read_pixels_typed(0, 0, 3, 1, constants::RGBA, constants::UNSIGNED_BYTE);
    assert!(bytes.is_empty());
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // PBO readback writes rows at the PACK_* offsets and preserves skipped bytes.
    ctx.pixel_storei(constants::PACK_ALIGNMENT, 8);
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 1);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, buffer);
    ctx.buffer_data(constants::PIXEL_PACK_BUFFER, &[0xAAu8; 12]);
    ctx.read_pixels_to_pbo(0, 0, 1, 2, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let data = &ctx.buffers.get(&buffer).expect("pbo").data;
    assert_eq!(&data[0..4], &[64, 128, 191, 255]);
    assert_eq!(&data[4..8], &[0xAA; 4]);
    assert_eq!(&data[8..12], &[64, 128, 191, 255]);

    ctx.buffer_data(constants::PIXEL_PACK_BUFFER, &[0xAAu8; 11]);
    ctx.read_pixels_to_pbo(0, 0, 1, 2, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.buffer_data(constants::PIXEL_PACK_BUFFER, &[0u8; 12]);
    ctx.read_pixels_to_pbo(0, 0, 1, 2, constants::RGBA, constants::UNSIGNED_BYTE, 8);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert!(ctx
        .read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::UNSIGNED_BYTE)
        .is_empty());
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, 0);
    ctx.read_pixels_to_pbo(0, 0, 1, 1, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn blit_rejects_identical_images_and_extreme_extents() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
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
    let fbo_a = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    let fbo_b = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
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
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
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

    let source = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, source);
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
    let read_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, read_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        source,
        0,
    );
    let dst_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, dst_tex);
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
    let write_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, write_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        dst_tex,
        0,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, read_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, write_fbo);
    ctx.blit_framebuffer(
        -1,
        0,
        i32::MAX,
        4,
        0,
        0,
        4,
        4,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn clear_buffer_type_mismatches_follow_attachment_classes() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let color0 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    let color1 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT1, constants::RGBA32I);
    let color2 = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT2, constants::RGBA32UI);
    ctx.draw_buffers(&[
        constants::COLOR_ATTACHMENT0,
        constants::COLOR_ATTACHMENT1,
        constants::COLOR_ATTACHMENT2,
    ]);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 0.0, 0.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear_bufferfv(constants::COLOR, 1, &[0.0, 0.0, 0.0, 0.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.clear_buffer_iv(constants::COLOR, 0, &[0, 0, 0, 0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.clear_buffer_iv(constants::COLOR, 1, &[-1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear_buffer_uiv(constants::COLOR, 1, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.clear_buffer_uiv(constants::COLOR, 2, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear_bufferfv(constants::COLOR, 1, &[0.0, 0.0, 0.0, 0.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.sync_framebuffer(fbo);
    let int_data = &ctx.renderbuffers.get(&color1).expect("int rb").data;
    let first = u32::from_le_bytes([int_data[0], int_data[1], int_data[2], int_data[3]]);
    assert_eq!(first, (-1i32) as u32);
    let uint_data = &ctx.renderbuffers.get(&color2).expect("uint rb").data;
    let first = u32::from_le_bytes([uint_data[0], uint_data[1], uint_data[2], uint_data[3]]);
    assert_eq!(first, 1);

    // Negative control: an all-normalized FBO accepts clearBufferfv and clear.
    let normalized = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, normalized);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0]);
    ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 1.0, 0.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let _ = color0;
}

#[test]
fn uniform_block_reflection_and_fragment_output_locations() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        layout(std140) uniform Xform { vec4 u_shift; };\n\
        void main(){ gl_Position = vec4(a_pos + u_shift.xy, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        layout(std140, row_major) uniform Block { mat4x3 m; vec4 b[2]; };\n\
        uniform float u_plain;\nuniform float u_arr[3];\nuniform float u_one[1];\n\
        layout(location = 0) out vec4 outA;\nlayout(location = 2) out vec4 outB[2];\n\
        void main(){ outA = vec4(m[0][0], b[1].x, u_plain, u_arr[1] + u_one[0]);\n\
        outB[0] = outA; outB[1] = outA; }";
    let prog = link(&mut ctx, vs, fs);

    assert_eq!(ctx.get_uniform_block_index(prog, "Xform"), 0);
    assert_eq!(ctx.get_uniform_block_index(prog, "Block"), 1);
    assert_eq!(
        ctx.get_uniform_block_index(prog, "Missing"),
        constants::INVALID_INDEX
    );
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 0).as_deref(),
        Some("Xform")
    );
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 1).as_deref(),
        Some("Block")
    );

    let names = [
        "u_plain", "u_arr", "u_arr[0]", "u_one[0]", "missing", "m", "b", "u_shift",
    ]
    .map(str::to_string);
    let indices = ctx
        .get_uniform_indices(prog, &names)
        .expect("uniform indices");
    {
        let program = ctx.programs.get(&prog).expect("program");
        let compiled = program.compiled.as_ref().expect("compiled");
        let expected = |name: &str| {
            compiled
                .uniforms
                .iter()
                .position(|uniform| uniform.name == name)
                .map_or(constants::INVALID_INDEX, |index| index as u32)
        };
        assert_eq!(indices[0], expected("u_plain"));
        assert_eq!(indices[1], expected("u_arr"));
        assert_eq!(indices[1], indices[2], "name[0] aliases the array");
        assert_eq!(indices[3], expected("u_one"));
        assert_eq!(indices[4], constants::INVALID_INDEX);
        assert_eq!(indices[5], expected("m"));
        assert_eq!(indices[6], expected("b"));
        assert_eq!(indices[7], expected("u_shift"));
    }
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 1, constants::UNIFORM_BLOCK_DATA_SIZE),
        Some(ParameterValue::Int(80))
    );
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 1, constants::UNIFORM_BLOCK_ACTIVE_UNIFORMS),
        Some(ParameterValue::Int(2))
    );
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 1, constants::UNIFORM_BLOCK_BINDING),
        Some(ParameterValue::Int(0))
    );
    let active_indices = match ctx.get_active_uniform_block_parameter(
        prog,
        1,
        constants::UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES,
    ) {
        Some(ParameterValue::Uints(values)) => values,
        other => panic!("unexpected active indices: {other:?}"),
    };
    assert_eq!(active_indices, vec![indices[5], indices[6]]);
    assert_eq!(
        ctx.get_active_uniform_block_parameter(
            prog,
            0,
            constants::UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER
        ),
        Some(ParameterValue::Bool(true))
    );
    assert_eq!(
        ctx.get_active_uniform_block_parameter(
            prog,
            0,
            constants::UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER
        ),
        Some(ParameterValue::Bool(false))
    );
    assert_eq!(
        ctx.get_active_uniform_block_parameter(
            prog,
            1,
            constants::UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER
        ),
        Some(ParameterValue::Bool(true))
    );
    ctx.uniform_block_binding(prog, 1, 3);
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 1, constants::UNIFORM_BLOCK_BINDING),
        Some(ParameterValue::Int(3))
    );
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 9, constants::UNIFORM_BLOCK_DATA_SIZE),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, 1, 0x1234),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    let m = indices[5];
    let b = indices[6];
    let plain = indices[0];
    let query = |ctx: &mut GlContext, indices: &[u32], pname: u32| {
        ctx.get_active_uniforms(prog, indices, pname)
            .expect("active uniform query")
    };
    assert_eq!(query(&mut ctx, &[m], constants::UNIFORM_TYPE), vec![0x8B6A]);
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_SIZE),
        vec![1, 2, 1]
    );
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_BLOCK_INDEX),
        vec![1, 1, -1]
    );
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_OFFSET),
        vec![0, 48, -1]
    );
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_ARRAY_STRIDE),
        vec![0, 16, -1]
    );
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_MATRIX_STRIDE),
        vec![16, 0, -1]
    );
    assert_eq!(
        query(&mut ctx, &[m, b, plain], constants::UNIFORM_IS_ROW_MAJOR),
        vec![1, 0, 0]
    );
    assert_eq!(
        ctx.get_active_uniforms(prog, &[9999], constants::UNIFORM_SIZE),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(ctx.get_active_uniforms(prog, &[m], 0x1234), None);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    assert_eq!(ctx.get_frag_data_location(prog, "outA"), 0);
    assert_eq!(ctx.get_frag_data_location(prog, "outB"), 2);
    assert_eq!(ctx.get_frag_data_location(prog, "outB[0]"), 2);
    assert_eq!(ctx.get_frag_data_location(prog, "outB[1]"), 3);
    assert_eq!(ctx.get_frag_data_location(prog, "outB[2]"), -1);
    assert_eq!(ctx.get_frag_data_location(prog, "missing"), -1);
    assert_eq!(ctx.get_frag_data_location(prog, "gl_FragColor"), -1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn draws_validate_bound_uniform_block_size_and_range() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform Block { vec4 tint; };\nout vec4 fragColor;\n\
        void main(){ fragColor = tint; }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 255]);

    let small = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, small);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &[0u8; 8]);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, small);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 255]);

    let ubo = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    let alignment = match ctx.get_parameter(constants::UNIFORM_BUFFER_OFFSET_ALIGNMENT) {
        ParameterValue::Int(value) => value as usize,
        other => panic!("unexpected alignment {other:?}"),
    };
    let mut data = vec![0u8; alignment + 16];
    for (offset, color) in [
        (0usize, [1.0f32, 0.0, 0.0, 1.0]),
        (alignment, [0.0f32, 1.0, 0.0, 1.0]),
    ] {
        for (index, value) in color.into_iter().enumerate() {
            let at = offset + index * 4;
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, alignment, 8);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 255]);

    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, alignment, 16);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 255]);

    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, ubo);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
}

#[test]
fn instance_uniform_block_arrays_bind_and_draw_per_instance() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        layout(std140) uniform Block { vec4 tint; } blocks[2];\n\
        out vec4 fragColor;\n\
        void main(){ fragColor = blocks[0].tint + blocks[1].tint; }";
    let prog = link(&mut ctx, vs, fs);
    assert_eq!(ctx.get_uniform_block_index(prog, "Block[0]"), 0);
    assert_eq!(ctx.get_uniform_block_index(prog, "Block[1]"), 1);
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 0).as_deref(),
        Some("Block[0]")
    );
    assert_eq!(
        ctx.get_active_uniform_block_name(prog, 1).as_deref(),
        Some("Block[1]")
    );
    for block in 0..2 {
        assert_eq!(
            ctx.get_active_uniform_block_parameter(prog, block, constants::UNIFORM_BLOCK_DATA_SIZE),
            Some(ParameterValue::Int(16))
        );
        let active = match ctx.get_active_uniform_block_parameter(
            prog,
            block,
            constants::UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES,
        ) {
            Some(ParameterValue::Uints(values)) => values,
            other => panic!("unexpected active indices: {other:?}"),
        };
        assert_eq!(active.len(), 1);
        assert_eq!(
            ctx.get_active_uniforms(prog, &active, constants::UNIFORM_OFFSET),
            Some(vec![0])
        );
        assert_eq!(
            ctx.get_active_uniforms(prog, &active, constants::UNIFORM_BLOCK_INDEX),
            Some(vec![block as i32])
        );
    }

    let red = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, red);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 0.0, 0.0, 1.0]));
    let green = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, green);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([0.0, 1.0, 0.0, 1.0]));
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, red);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 1, green);
    ctx.uniform_block_binding(prog, 0, 0);
    ctx.uniform_block_binding(prog, 1, 1);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 255, 0, 255]);
}

fn sized_context(width: u32, height: u32, depth: bool, stencil: bool) -> GlContext {
    GlContext::new(ContextConfig {
        width,
        height,
        api: GlApi::WebGl2,
        depth,
        stencil,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context")
}

const VRS_SMOOTH_VS: &str = "#version 300 es\nprecision highp float;\n\
    in vec2 a_pos;\nout vec4 v_color;\n\
    void main(){ v_color = vec4(a_pos * 0.5 + 0.5, 0.25, 1.0);\n\
    gl_Position = vec4(a_pos, 0.0, 1.0); }";
const VRS_SMOOTH_FS: &str = "#version 300 es\nprecision highp float;\n\
    in vec4 v_color;\nout vec4 fragColor;\n\
    void main(){ vec3 c = v_color.rgb; fragColor = vec4(c * c, 1.0); }";

fn render_smooth_vrs(quality: GlQuality, viewport_size: i32) -> Vec<u8> {
    let mut ctx = sized_context(128, 128, true, false);
    ctx.set_quality(quality);
    let prog = link(&mut ctx, VRS_SMOOTH_VS, VRS_SMOOTH_FS);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, viewport_size, viewport_size);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LEQUAL);
    ctx.depth_mask(true);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.read_pixels(0, 0, viewport_size, viewport_size)
}

#[test]
fn vrs_2x2_requires_a_large_viewport_not_only_a_large_target() {
    let exact = render_smooth_vrs(GlQuality::exact(), 128);
    let balanced = render_smooth_vrs(GlQuality::balanced(), 128);
    assert_ne!(
        exact, balanced,
        "a 128x128 viewport must still enable VRS on a smooth shader"
    );

    let exact_small = render_smooth_vrs(GlQuality::exact(), 64);
    let balanced_small = render_smooth_vrs(GlQuality::balanced(), 64);
    assert_eq!(
        exact_small, balanced_small,
        "a 64x64 viewport must disable VRS even on a 128x128 target"
    );
}

fn render_integer_vrs(quality: GlQuality) -> Vec<u8> {
    let mut ctx = sized_context(128, 128, false, false);
    ctx.set_quality(quality);
    let fs = "#version 300 es\nprecision highp float;\nin vec4 v_color;\n\
        out ivec4 fragColor;\n\
        void main(){ fragColor = ivec4(v_color * 255.0); }";
    let prog = link(&mut ctx, VRS_SMOOTH_VS, fs);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA32I, 128, 128);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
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
    ctx.viewport(0, 0, 128, 128);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.sync_framebuffer(fbo);
    ctx.renderbuffers
        .get(&rb)
        .expect("integer renderbuffer")
        .data
        .clone()
}

#[test]
fn vrs_2x2_skips_integer_color_targets() {
    let exact = render_integer_vrs(GlQuality::exact());
    let balanced = render_integer_vrs(GlQuality::balanced());
    assert_eq!(
        exact, balanced,
        "integer color targets must never use 2x2 quad-centre shading"
    );
}

fn render_textured_vrs(quality: GlQuality, linear: bool) -> Vec<u8> {
    let mut ctx = sized_context(128, 128, true, false);
    ctx.set_quality(quality);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        out vec2 v_uv;\nvoid main(){ v_uv = a_pos * 0.5 + 0.5;\n\
        gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D u_tex;\nin vec2 v_uv;\nout vec4 c;\n\
        void main(){ vec3 t = texture(u_tex, v_uv).rgb * 0.75;\n\
        c = vec4(t + vec3(0.01), 1.0); }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let mut bytes = Vec::with_capacity(17 * 17 * 4);
    for y in 0..17u32 {
        for x in 0..17u32 {
            let checker = (x + y) & 1;
            bytes.extend_from_slice(&[
                if checker == 0 { 255 } else { 0 },
                if (x * 3 + y) & 1 == 0 { 200 } else { 30 },
                if (x + y * 5) & 1 == 0 { 40 } else { 220 },
                255,
            ]);
        }
    }
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        17,
        17,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        if linear {
            constants::LINEAR
        } else {
            constants::NEAREST
        } as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        if linear {
            constants::LINEAR
        } else {
            constants::NEAREST
        } as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_S,
        constants::CLAMP_TO_EDGE as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_T,
        constants::CLAMP_TO_EDGE as i32,
    );
    let loc = ctx.get_uniform_location(prog, "u_tex");
    ctx.uniform1i(loc, 0);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LEQUAL);
    ctx.depth_mask(true);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.read_pixels(0, 0, 128, 128)
}

#[test]
fn vrs_2x2_skips_nearest_filtered_samplers() {
    let linear_exact = render_textured_vrs(GlQuality::exact(), true);
    let linear_balanced = render_textured_vrs(GlQuality::balanced(), true);
    assert_ne!(
        linear_exact, linear_balanced,
        "a LINEAR sampler must still enable VRS on a smooth textured quad"
    );
    let nearest_exact = render_textured_vrs(GlQuality::exact(), false);
    let nearest_balanced = render_textured_vrs(GlQuality::balanced(), false);
    assert_eq!(
        nearest_exact, nearest_balanced,
        "a NEAREST-filtered texture must disable VRS 2x2"
    );
}

fn render_offscreen_fbo_vrs(quality: GlQuality) -> Vec<u8> {
    let mut ctx = sized_context(128, 128, false, false);
    ctx.set_quality(quality);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        out vec2 v_uv;\nvoid main(){ v_uv = a_pos * 0.5 + 0.5;\n\
        gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D u_tex;\nuniform vec4 u_scale;\nin vec2 v_uv;\nout vec4 c;\n\
        void main(){ c = texture(u_tex, v_uv) * u_scale; }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let mut bytes = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let hi = ((x >> 1) + (y >> 1)) & 1 == 0;
            bytes.extend_from_slice(&[
                if hi { 255 } else { 0 },
                if (x + y) & 1 == 0 { 255 } else { 0 },
                0,
                255,
            ]);
        }
    }
    let src_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, src_tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        64,
        64,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&bytes),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::LINEAR as i32,
    );
    let fbo_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, fbo_tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RG8,
        128,
        128,
        constants::RG,
        constants::UNSIGNED_BYTE,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        fbo_tex,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.bind_texture(constants::TEXTURE_2D, src_tex);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
    ctx.uniform4fv(
        ctx.get_uniform_location(prog, "u_scale"),
        &[1.0, 1.0, 1.0, 1.0],
    );
    ctx.viewport(0, 0, 128, 128);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.read_pixels(0, 0, 128, 128)
}

#[test]
fn vrs_2x2_skips_offscreen_framebuffers() {
    let exact = render_offscreen_fbo_vrs(GlQuality::exact());
    let balanced = render_offscreen_fbo_vrs(GlQuality::balanced());
    assert_eq!(
        exact, balanced,
        "offscreen FBO draws must not apply 2x2 VRS block shading"
    );
}

#[test]
fn vrs_sampler_helper_flags_nearest_compare_and_integer_samplers() {
    let mut bound = BoundSamplers::new();
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        2,
        2,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&[10u8; 16]),
        UnpackParams::default(),
    )
    .expect("rgba8 upload");
    let linear = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, linear));
    assert!(
        !bound.has_vrs_incompatible_sampler(),
        "linear rgba8 is safe"
    );

    let mut nearest_min = linear;
    nearest_min.min_filter = FilterMode::Nearest;
    assert!(bound.bind(0, &tex, nearest_min));
    assert!(bound.has_vrs_incompatible_sampler());

    let mut nearest_mag = linear;
    nearest_mag.mag_filter = FilterMode::Nearest;
    assert!(bound.bind(0, &tex, nearest_mag));
    assert!(bound.has_vrs_incompatible_sampler());

    let mut compare = linear;
    compare.compare_mode = constants::COMPARE_REF_TO_TEXTURE;
    assert!(bound.bind(0, &tex, compare));
    assert!(bound.has_vrs_incompatible_sampler());

    let mut integer = Texture::new(TextureTarget::Tex2D);
    integer.upload_integer_2d(0, 0, 2, 2, TexFormat::R8I, &[1.0; 4]);
    assert!(bound.bind(0, &integer, linear));
    assert!(
        bound.has_vrs_incompatible_sampler(),
        "integer textures must disable VRS"
    );
}

#[test]
fn a_feedback_capture_drops_vertices_cached_from_the_buffer_it_wrote() {
    let mut ctx = context(GlApi::WebGl2);
    let draw_vs = "#version 300 es\nlayout(location = 0) in vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let draw = link(&mut ctx, draw_vs, TF_FS);
    let capture_vs = "#version 300 es\nout vec2 moved;\n\
        void main(){ moved = vec2(-2.0); gl_Position = vec4(0.0); }";
    let capture = tf_program(
        &mut ctx,
        capture_vs,
        &["moved"],
        constants::SEPARATE_ATTRIBS,
    );
    let points: Vec<u8> = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &points);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 0, 0);
    let frame = |ctx: &mut GlContext| {
        ctx.use_program(draw);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.read_pixels(2, 2, 1, 1)
    };
    assert_eq!(frame(&mut ctx), vec![255; 4]);
    assert_eq!(frame(&mut ctx), vec![255; 4]);
    assert_eq!(ctx.clip_cache_hits, 1, "the unchanged buffer is reused");

    let empty = ctx.create_vertex_array();
    ctx.bind_vertex_array(empty);
    ctx.bind_buffer(constants::ARRAY_BUFFER, 0);
    let feedback = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, feedback);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, vbo);
    ctx.use_program(capture);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    ctx.end_transform_feedback();
    ctx.disable(constants::RASTERIZER_DISCARD);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, 0);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    ctx.bind_vertex_array(0);

    assert_eq!(frame(&mut ctx), vec![0, 0, 0, 255]);
}

const TF_FS: &str = "#version 300 es\nprecision mediump float;\n\
    out vec4 out_color;\nvoid main(void) { out_color = vec4(1.0); }";

fn tf_program(ctx: &mut GlContext, vs_src: &str, varyings: &[&str], mode: u32) -> u32 {
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, vs_src);
    assert!(
        ctx.compile_shader(vs),
        "vertex shader: {}",
        ctx.get_shader_info_log(vs)
    );
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, TF_FS);
    assert!(
        ctx.compile_shader(fs),
        "fragment shader: {}",
        ctx.get_shader_info_log(fs)
    );
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    let names: Vec<String> = varyings.iter().map(|name| (*name).to_string()).collect();
    ctx.transform_feedback_varyings(prog, names, mode);
    assert!(
        ctx.link_program(prog),
        "program link: {}",
        ctx.get_program_info_log(prog)
    );
    prog
}

fn read_tf_floats(ctx: &mut GlContext, out: u32, count: usize) -> Vec<f32> {
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    let mut bytes = vec![0u8; count * 4];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

#[test]
fn uniform_block_count_and_bind_buffer_base_bind_the_generic_target() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        layout(std140) uniform color_ubo { vec4 color; };\n\
        out vec4 fragColor;\nvoid main(){ fragColor = color; }";
    let prog = link(&mut ctx, vs, fs);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::ACTIVE_UNIFORM_BLOCKS),
        Some(1)
    );
    let plain = link(
        &mut ctx,
        vs,
        "#version 300 es\nprecision highp float;\nout vec4 fragColor;\n\
            void main(){ fragColor = vec4(1.0); }",
    );
    assert_eq!(
        ctx.get_program_parameter(plain, constants::ACTIVE_UNIFORM_BLOCKS),
        Some(0),
        "a program without uniform blocks reports zero"
    );
    let index = ctx.get_uniform_block_index(prog, "color_ubo");
    assert_ne!(index, constants::INVALID_INDEX);
    assert_eq!(
        ctx.get_active_uniform_block_parameter(prog, index, constants::UNIFORM_BLOCK_DATA_SIZE),
        Some(ParameterValue::Int(16))
    );

    let red = ctx.create_buffer();
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, red);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_parameter(constants::UNIFORM_BUFFER_BINDING),
        ParameterValue::Int(red as i32),
        "bindBufferBase also binds the generic UNIFORM_BUFFER target"
    );
    ctx.buffer_data_zeroed(constants::UNIFORM_BUFFER, 16);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "bufferData sees the generic binding bindBufferBase set"
    );
    ctx.buffer_sub_data(
        constants::UNIFORM_BUFFER,
        0,
        &rgba_bytes([1.0, 0.0, 0.0, 1.0]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform_block_binding(prog, index, 0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

    let green = ctx.create_buffer();
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 1, green);
    ctx.buffer_data_zeroed(constants::UNIFORM_BUFFER, 16);
    ctx.buffer_sub_data(
        constants::UNIFORM_BUFFER,
        0,
        &rgba_bytes([0.0, 1.0, 0.0, 1.0]),
    );
    ctx.uniform_block_binding(prog, index, 1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 255]);
    let _ = plain;
}

#[test]
fn transform_feedback_checks_buffer_range_size_at_draw_not_bind() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in float in_value;\nout float out_value;\n\
        void main(){ out_value = in_value; gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_value"], constants::SEPARATE_ATTRIBS);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let input: Vec<u8> = [1.0f32, 2.0, 3.0, 4.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &input);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 0, 0);

    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 8);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.use_program(prog);
    ctx.bind_buffer_range(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out, 0, 16);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "a range larger than the buffer is legal at bind time"
    );
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays(constants::POINTS, 0, 4);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "the too-small range rejects the draw"
    );
    ctx.end_transform_feedback();

    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 16);
    ctx.bind_buffer_range(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out, 0, 16);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(read_tf_floats(&mut ctx, out, 4), vec![1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn pbo_uploads_and_readbacks_reject_transform_feedback_buffers() {
    let mut ctx = context(GlApi::WebGl2);
    let tf_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, tf_buffer);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 16);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, tf_buffer);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);

    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, tf_buffer);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    let other = ctx.create_buffer();
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, other);
    ctx.buffer_data(constants::PIXEL_UNPACK_BUFFER, &[1, 2, 3, 255]);
    ctx.tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.get_error();
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, tf_buffer);
    ctx.read_pixels_to_pbo(0, 0, 1, 1, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, other);
    ctx.buffer_data_zeroed(constants::PIXEL_PACK_BUFFER, 4);
    ctx.read_pixels_to_pbo(0, 0, 1, 1, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn transform_feedback_unwritten_outputs_default_to_zero_per_lane() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in float a;\nout vec4 out_data;\n\
        void main(){ if (a > 0.0) { out_data = vec4(a, 2.0, 3.0, 4.0); }\n\
        gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_data"], constants::SEPARATE_ATTRIBS);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let input: Vec<u8> = [-1.0f32, 1.0, -2.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &input);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 0, 0);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 48);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        read_tf_floats(&mut ctx, out, 12),
        vec![0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0]
    );
}

#[test]
fn transform_feedback_unwritten_uniform_branch_defaults_to_zero() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 in_data;
uniform int flag;
out vec4 out_data;
void main(void) {
    if (flag > 0) {
        out_data = in_data + vec4(2.0, 3.0, 4.0, 5.0);
    }
    gl_Position = vec4(0.0);
}"#;
    let fs = "#version 300 es\nprecision mediump float;\n\
        out vec4 out_color;\nvoid main(void) { out_color = vec4(1.0); }";
    let compile = |ctx: &mut GlContext, flag: i32| -> u32 {
        let vs_id = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs_id, vs);
        assert!(
            ctx.compile_shader(vs_id),
            "vertex shader: {}",
            ctx.get_shader_info_log(vs_id)
        );
        let fs_id = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs_id, fs);
        assert!(ctx.compile_shader(fs_id));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs_id);
        ctx.attach_shader(prog, fs_id);
        ctx.transform_feedback_varyings(
            prog,
            vec!["out_data".to_string()],
            constants::SEPARATE_ATTRIBS,
        );
        assert!(
            ctx.link_program(prog),
            "program link: {}",
            ctx.get_program_info_log(prog)
        );
        ctx.use_program(prog);
        let loc = ctx.get_uniform_location(prog, "flag");
        ctx.uniform1i(loc, flag);
        prog
    };
    let in_buf = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, in_buf);
    let input: Vec<u8> = [
        1.0f32, 2.0, 3.0, 4.0, 2.0, 4.0, 8.0, 16.0, 0.75, 0.5, 0.25, 0.0,
    ]
    .iter()
    .flat_map(|value| value.to_le_bytes())
    .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &input);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 48);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);

    let _ = compile(&mut ctx, 1);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        read_tf_floats(&mut ctx, out, 12),
        vec![3.0, 5.0, 7.0, 9.0, 4.0, 7.0, 12.0, 21.0, 2.75, 3.5, 4.25, 5.0]
    );

    let _ = compile(&mut ctx, 0);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        read_tf_floats(&mut ctx, out, 12),
        vec![0.0f32; 12],
        "an unwritten transform feedback output must read zero, not the prior program's value"
    );
}

#[test]
fn separate_mode_supports_matrix_varyings_and_reports_the_limit() {
    let mut ctx = context(GlApi::WebGl2);
    let limit = ctx.get_parameter(constants::MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS);
    let ParameterValue::Int(limit) = limit else {
        panic!("expected an integer limit");
    };
    assert!(limit >= 4, "the GLES minimum is four separate components");
    assert_eq!(limit, MAX_TF_SEPARATE_COMPONENTS as i32);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a;
out mat3 m;
void main() {
    m = mat3(a.x, a.y, a.z, a.x, a.y, a.z, a.x, a.y, a.z);
    gl_Position = a;
}"#;
    let prog = tf_program(&mut ctx, vs, &["m"], constants::SEPARATE_ATTRIBS);
    let (name, ty, size) = ctx
        .get_transform_feedback_varying(prog, 0)
        .expect("varying");
    assert_eq!((name.as_str(), ty, size), ("m", 0x8B5B, 1));
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let input: Vec<u8> = [1.0f32, 2.0, 3.0, 4.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &input);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 48);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        read_tf_floats(&mut ctx, out, 9),
        vec![1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0]
    );
}

#[test]
fn deleting_buffers_detaches_the_bound_vao_and_defers_other_vao_holders() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision mediump float;\nout vec4 c;\n\
        void main(){ c = vec4(1.0, 0.0, 0.0, 1.0); }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let points: Vec<u8> = [-1.0f32, -1.0, 1.0, -1.0, -1.0, 1.0]
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &points);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.bind_vertex_array(0);
    ctx.delete_buffer(vbo);
    assert!(ctx.buffers.contains_key(&vbo));
    assert!(ctx.deferred_deleted_buffers.contains(&vbo));
    ctx.bind_vertex_array(vao);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(2, 2, 1, 1), vec![255, 0, 0, 255]);
    ctx.delete_vertex_array(vao);
    assert!(!ctx.buffers.contains_key(&vbo));
    assert!(!ctx.deferred_deleted_buffers.contains(&vbo));

    let shared = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, shared);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 32]);
    let va = ctx.create_vertex_array();
    ctx.bind_vertex_array(va);
    ctx.bind_buffer(constants::ARRAY_BUFFER, shared);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    let vb = ctx.create_vertex_array();
    ctx.bind_vertex_array(vb);
    ctx.bind_buffer(constants::ARRAY_BUFFER, shared);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.bind_vertex_array(va);
    ctx.delete_buffer(shared);
    assert_eq!(
        ctx.get_vertex_attrib(0, constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
        Some(ParameterValue::Int(0)),
        "the bound VAO detaches the deleted buffer"
    );
    assert!(ctx.buffers.contains_key(&shared));
    ctx.bind_vertex_array(vb);
    assert_eq!(
        ctx.get_vertex_attrib(0, constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
        Some(ParameterValue::Int(shared as i32)),
        "an unbound VAO keeps the deleted buffer attached"
    );
    ctx.delete_buffer(shared);
    assert_eq!(
        ctx.get_vertex_attrib(0, constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING),
        Some(ParameterValue::Int(shared as i32)),
        "deleting an already deleted buffer is a no-op"
    );
    ctx.delete_vertex_array(vb);
    assert!(!ctx.buffers.contains_key(&shared));

    let solo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, solo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 32]);
    let vc = ctx.create_vertex_array();
    ctx.bind_vertex_array(vc);
    ctx.bind_buffer(constants::ARRAY_BUFFER, solo);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.delete_buffer(solo);
    assert!(
        !ctx.buffers.contains_key(&solo),
        "a buffer with no remaining holder is reaped immediately"
    );
}

#[test]
fn renderbuffer_parameters_report_component_and_depth_stencil_bits() {
    let mut ctx = context(GlApi::WebGl2);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    assert_eq!(
        ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, constants::RENDERBUFFER_WIDTH),
        ParameterValue::Int(0)
    );
    for pname in [
        constants::RENDERBUFFER_RED_SIZE,
        constants::RENDERBUFFER_GREEN_SIZE,
        constants::RENDERBUFFER_BLUE_SIZE,
        constants::RENDERBUFFER_ALPHA_SIZE,
        constants::RENDERBUFFER_DEPTH_SIZE,
        constants::RENDERBUFFER_STENCIL_SIZE,
    ] {
        assert_eq!(
            ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, pname),
            ParameterValue::Int(0),
            "unallocated renderbuffer size {pname:#x}"
        );
    }
    let sizes = |ctx: &mut GlContext, pnames: [u32; 6]| -> [i32; 6] {
        pnames.map(
            |pname| match ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, pname) {
                ParameterValue::Int(value) => value,
                other => panic!("unexpected renderbuffer parameter: {other:?}"),
            },
        )
    };
    let all = [
        constants::RENDERBUFFER_RED_SIZE,
        constants::RENDERBUFFER_GREEN_SIZE,
        constants::RENDERBUFFER_BLUE_SIZE,
        constants::RENDERBUFFER_ALPHA_SIZE,
        constants::RENDERBUFFER_DEPTH_SIZE,
        constants::RENDERBUFFER_STENCIL_SIZE,
    ];
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 4, 4);
    assert_eq!(sizes(&mut ctx, all), [8, 8, 8, 8, 0, 0]);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::R8, 4, 4);
    assert_eq!(sizes(&mut ctx, all), [8, 0, 0, 0, 0, 0]);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH24_STENCIL8, 4, 4);
    assert_eq!(sizes(&mut ctx, all), [0, 0, 0, 0, 24, 8]);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
    assert_eq!(sizes(&mut ctx, all), [0, 0, 0, 0, 16, 0]);
    assert_eq!(
        ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, 0x1234),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn implementation_color_read_follows_read_attachment_and_completeness() {
    let mut ctx = context(GlApi::WebGl2);
    let read_pair = |ctx: &mut GlContext| -> (ParameterValue, ParameterValue) {
        (
            ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_FORMAT),
            ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_TYPE),
        )
    };
    assert_eq!(
        read_pair(&mut ctx),
        (
            ParameterValue::Int(constants::RGBA as i32),
            ParameterValue::Int(constants::UNSIGNED_BYTE as i32)
        )
    );
    ctx.enable_extension("EXT_color_buffer_float");
    for (format, expected) in [
        (
            constants::RGBA8,
            (constants::RGBA, constants::UNSIGNED_BYTE),
        ),
        (constants::RGBA32F, (constants::RGBA, constants::FLOAT)),
        (constants::RGBA16F, (constants::RGBA, constants::FLOAT)),
        (
            constants::RGBA32I,
            (constants::RGBA_INTEGER, constants::INT),
        ),
        (
            constants::RGBA32UI,
            (constants::RGBA_INTEGER, constants::UNSIGNED_INT),
        ),
    ] {
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        let _ = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, format);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE,
            "format {format:#x}"
        );
        assert_eq!(
            read_pair(&mut ctx),
            (
                ParameterValue::Int(expected.0 as i32),
                ParameterValue::Int(expected.1 as i32)
            ),
            "format {format:#x}"
        );
    }

    let incomplete = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, incomplete);
    assert_eq!(
        read_pair(&mut ctx),
        (ParameterValue::Unsupported, ParameterValue::Unsupported)
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let _ = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    ctx.read_buffer(constants::NONE);
    assert_eq!(
        ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_FORMAT),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(
        ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_TYPE),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

fn sampler_test_context() -> GlContext {
    let mut ctx = context(GlApi::WebGl2);
    covering_triangle(&mut ctx);
    ctx
}

fn sampler_texture(ctx: &mut GlContext, internal: u32, format: u32, ty: u32) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 2, 2, format, ty, None);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "texture {internal:#x}"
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
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_S,
        constants::CLAMP_TO_EDGE as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_WRAP_T,
        constants::CLAMP_TO_EDGE as i32,
    );
    tex
}

fn expect_sampler_draw(ctx: &mut GlContext, prog: u32, tex: u32, expected: u32) {
    ctx.use_program(prog);
    let loc = ctx.get_uniform_location(prog, "u_tex");
    ctx.uniform1i(loc, 0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), expected, "sampler draw error");
}

#[test]
fn sampler_type_mismatches_generate_invalid_operation_at_draw_time() {
    let mut ctx = sampler_test_context();
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs_float = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D u_tex;\nout vec4 c;\n\
        void main(){ c = vec4(texture(u_tex, vec2(0.0))); }";
    let fs_signed = "#version 300 es\nprecision highp float;\n\
        uniform highp isampler2D u_tex;\nout vec4 c;\n\
        void main(){ c = vec4(texture(u_tex, vec2(0.0))); }";
    let fs_unsigned = "#version 300 es\nprecision highp float;\n\
        uniform highp usampler2D u_tex;\nout vec4 c;\n\
        void main(){ c = vec4(texture(u_tex, vec2(0.0))); }";
    let fs_shadow = "#version 300 es\nprecision highp float;\n\
        uniform highp sampler2DShadow u_tex;\nout vec4 c;\n\
        void main(){ c = vec4(texture(u_tex, vec3(0.0))); }";
    let float_prog = link(&mut ctx, vs, fs_float);
    let signed_prog = link(&mut ctx, vs, fs_signed);
    let unsigned_prog = link(&mut ctx, vs, fs_unsigned);
    let shadow_prog = link(&mut ctx, vs, fs_shadow);

    let rgba8 = sampler_texture(
        &mut ctx,
        constants::RGBA8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
    );
    let rgba8i = sampler_texture(
        &mut ctx,
        constants::RGBA8I,
        constants::RGBA_INTEGER,
        constants::BYTE,
    );
    let rgba8ui = sampler_texture(
        &mut ctx,
        constants::RGBA8UI,
        constants::RGBA_INTEGER,
        constants::UNSIGNED_BYTE,
    );
    let depth = sampler_texture(
        &mut ctx,
        constants::DEPTH_COMPONENT24,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_INT,
    );
    let ok = constants::NO_ERROR;
    let bad = constants::INVALID_OPERATION;
    for (tex, expected) in [
        (rgba8, [ok, bad, bad, bad]),
        (rgba8i, [bad, ok, bad, bad]),
        (rgba8ui, [bad, bad, ok, bad]),
        (depth, [ok, bad, bad, bad]),
    ] {
        for (prog, expected) in [
            (float_prog, expected[0]),
            (signed_prog, expected[1]),
            (unsigned_prog, expected[2]),
            (shadow_prog, expected[3]),
        ] {
            expect_sampler_draw(&mut ctx, prog, tex, expected);
        }
    }
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    expect_sampler_draw(&mut ctx, float_prog, depth, bad);
    expect_sampler_draw(&mut ctx, shadow_prog, depth, ok);
    expect_sampler_draw(&mut ctx, signed_prog, depth, bad);
    expect_sampler_draw(&mut ctx, unsigned_prog, depth, bad);

    let sampler = ctx.create_sampler();
    ctx.sampler_parameteri(
        sampler,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.sampler_parameteri(
        sampler,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.sampler_parameteri(
        sampler,
        constants::TEXTURE_COMPARE_MODE,
        constants::NONE as i32,
    );
    ctx.bind_sampler(0, sampler);
    expect_sampler_draw(&mut ctx, float_prog, depth, ok);
    expect_sampler_draw(&mut ctx, shadow_prog, depth, bad);
    ctx.sampler_parameteri(
        sampler,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    expect_sampler_draw(&mut ctx, float_prog, depth, bad);
    expect_sampler_draw(&mut ctx, shadow_prog, depth, ok);
    ctx.bind_sampler(0, 0);
    expect_sampler_draw(&mut ctx, float_prog, rgba8, ok);
}

#[test]
fn deleted_transform_feedback_buffer_stays_attached_until_its_object_is_deleted() {
    let mut ctx = context(GlApi::WebGl2);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 16);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    ctx.delete_buffer(out);
    assert!(ctx.buffers.contains_key(&out));
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_BINDING, 0),
        ParameterValue::Int(out as i32)
    );
    ctx.delete_buffer(out);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_BINDING, 0),
        ParameterValue::Int(out as i32),
        "deleting a deleted buffer a second time must not unbind it"
    );
    ctx.delete_transform_feedback(tf);
    assert!(!ctx.buffers.contains_key(&out));
}

fn uniform_offset(ctx: &GlContext, prog: u32, name: &str) -> usize {
    ctx.programs
        .get(&prog)
        .expect("program")
        .compiled
        .as_ref()
        .expect("compiled")
        .uniforms
        .iter()
        .find(|uniform| uniform.name == name)
        .and_then(|uniform| uniform.fs_offset.or(uniform.vs_offset))
        .unwrap_or_else(|| panic!("missing uniform {name}")) as usize
}

#[test]
fn ubo_member_lanes_decode_by_declared_type_and_std140_stride_holds() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        layout(std140) uniform Data { int i; uint u; bool b; vec4 f; };\n\
        out vec4 c;\nvoid main(){ c = vec4(float(i), float(u), b ? 1.0 : 0.0, f.x); }";
    let prog = link(&mut ctx, vs, fs);
    let block = ctx.get_uniform_block_index(prog, "Data");
    assert_ne!(block, constants::INVALID_INDEX);
    let mut data = vec![0u8; 32];
    data[0..4].copy_from_slice(&7i32.to_le_bytes());
    data[4..8].copy_from_slice(&0x8000_0000u32.to_le_bytes());
    data[8..12].copy_from_slice(&1u32.to_le_bytes());
    data[16..20].copy_from_slice(&0.25f32.to_le_bytes());
    let ubo = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, ubo);
    ctx.uniform_block_binding(prog, block, 0);
    ctx.sync_uniform_blocks(prog);
    let i_at = uniform_offset(&ctx, prog, "i");
    let u_at = uniform_offset(&ctx, prog, "u");
    let b_at = uniform_offset(&ctx, prog, "b");
    let f_at = uniform_offset(&ctx, prog, "f");
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(slots[i_at].to_bits(), 7, "int lane keeps its raw bits");
    assert_eq!(
        slots[u_at].to_bits(),
        0x8000_0000,
        "uint keeps the raw register bits"
    );
    assert_eq!(
        slots[b_at].to_bits(),
        u32::MAX,
        "nonzero bool lane is an all-ones mask"
    );
    assert_eq!(slots[f_at], 0.25, "float lane decodes as f32 bits");

    // Negative control: raw float bits in an int member keep their bit pattern.
    data[0..4].copy_from_slice(&1.5f32.to_le_bytes());
    data[8..12].copy_from_slice(&0u32.to_le_bytes());
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.sync_uniform_blocks(prog);
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(
        slots[i_at].to_bits(),
        1.5f32.to_bits(),
        "int lane must not reinterpret float bits as a number"
    );
    assert_eq!(slots[b_at], 0.0, "zero bool lane decodes to zero");

    // Row-major non-square std140 matrices use four slots per row, and arrays stride by 16 bytes.
    let fs_matrix = "#version 300 es\nprecision highp float;\n\
        layout(std140, row_major) uniform MatrixBlock { mat2x3 m; float arr[3]; };\n\
        out vec4 c;\nvoid main(){ c = vec4(m[0][0], arr[1], 0.0, 1.0); }";
    let prog_matrix = link(&mut ctx, vs, fs_matrix);
    let block = ctx.get_uniform_block_index(prog_matrix, "MatrixBlock");
    assert_ne!(block, constants::INVALID_INDEX);
    let mut matrix_data = vec![0u8; 96];
    for (slot, value) in [
        (0usize, 1.0f32),
        (1, 2.0),
        (4, 3.0),
        (5, 4.0),
        (8, 5.0),
        (9, 6.0),
    ] {
        let at = slot * 4;
        matrix_data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (slot, value) in [(12usize, 7.0f32), (16, 8.0), (20, 9.0)] {
        let at = slot * 4;
        matrix_data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let matrix_ubo = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, matrix_ubo);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &matrix_data);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, matrix_ubo);
    ctx.uniform_block_binding(prog_matrix, block, 0);
    ctx.sync_uniform_blocks(prog_matrix);
    let m_at = uniform_offset(&ctx, prog_matrix, "m");
    let arr_at = uniform_offset(&ctx, prog_matrix, "arr");
    let slots = &ctx.programs.get(&prog_matrix).expect("program").fs_uniforms;
    assert_eq!(
        (
            slots[m_at],
            slots[m_at + 1],
            slots[m_at + 4],
            slots[m_at + 5],
            slots[m_at + 8],
            slots[m_at + 9]
        ),
        (1.0, 2.0, 3.0, 4.0, 5.0, 6.0),
        "row-major mat2x3 rows land on std140 16-byte strides"
    );
    assert_eq!(
        (slots[arr_at], slots[arr_at + 4], slots[arr_at + 8]),
        (7.0, 8.0, 9.0),
        "std140 scalar array elements stride by four slots"
    );
}

#[test]
fn srgb_renderbuffer_format_and_blit_missing_channels() {
    let mut ctx = context(GlApi::WebGl2);
    enable_test_extensions(&mut ctx);
    let srgb_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, srgb_fbo);
    let srgb = attach_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::SRGB8_ALPHA8,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.attachment_color_format(&Attachment::Renderbuffer { id: srgb }),
        ColorFormat::Srgb8Alpha8
    );
    ctx.clear_color(0.5, 0.5, 0.5, 0.5);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "clear srgb");
    let fbo = ctx.bound_draw_fbo;
    assert_eq!(
        ctx.framebuffers.get(&fbo).expect("fbo").target.colors[0]
            .as_ref()
            .expect("srgb plane")
            .read_rgba(0)
            .map(|value| (value * 255.0).round() as u8),
        [128, 128, 128, 128],
        "read_rgba decodes the sRGB plane back to linear"
    );
    ctx.sync_framebuffer(fbo);
    let rb = ctx.renderbuffers.get(&srgb).expect("srgb renderbuffer");
    assert_eq!(
        &rb.data[0..4],
        &[188, 188, 188, 128],
        "sRGB renderbuffer stores encoded RGB and linear alpha"
    );
    let linear = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    assert_eq!(
        ctx.attachment_color_format(&Attachment::Renderbuffer { id: linear }),
        ColorFormat::Rgba8,
        "RGBA8 stays linear"
    );

    // Blitting from an attachment without an alpha channel forces opaque destination alpha.
    for (format, expected) in [
        (constants::R8, [64u8, 0, 0, 255]),
        (constants::RG8, [64, 128, 0, 255]),
        (constants::RGB8, [64, 128, 191, 255]),
        (constants::RGB565, [66, 130, 189, 255]),
        (constants::R32F, [64, 0, 0, 255]),
        (constants::RG32F, [64, 128, 0, 255]),
        (constants::R11F_G11F_B10F, [64, 128, 191, 255]),
    ] {
        let (src_fbo, _) = {
            let rb = ctx.create_renderbuffer();
            ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
            ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 1, 1);
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "storage {format:#x}");
            let fbo = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            ctx.framebuffer_renderbuffer(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::RENDERBUFFER,
                rb,
            );
            (fbo, rb)
        };
        ctx.clear_color(0.25, 0.5, 0.75, 0.5);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let (dst_fbo, dst_rb) = {
            let rb = ctx.create_renderbuffer();
            ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
            ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 1, 1);
            let fbo = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            ctx.framebuffer_renderbuffer(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::RENDERBUFFER,
                rb,
            );
            (fbo, rb)
        };
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, src_fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst_fbo);
        ctx.blit_framebuffer(
            0,
            0,
            1,
            1,
            0,
            0,
            1,
            1,
            constants::COLOR_BUFFER_BIT,
            constants::NEAREST,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "blit {format:#x}");
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, dst_fbo);
        let pixel = ctx.read_pixels(0, 0, 1, 1);
        assert_eq!(&pixel[..4], &expected, "blit from {format:#x}");
        let _ = dst_rb;
    }

    // Negative control: an RGBA source keeps its partial alpha through the blit.
    let alpha_src = {
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 1, 1);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        fbo
    };
    ctx.clear_color(0.25, 0.5, 0.75, 0.25);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let alpha_dst = {
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 1, 1);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        fbo
    };
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, alpha_src);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, alpha_dst);
    ctx.blit_framebuffer(
        0,
        0,
        1,
        1,
        0,
        0,
        1,
        1,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, alpha_dst);
    assert_eq!(
        &ctx.read_pixels(0, 0, 1, 1)[..4],
        &[64, 128, 191, 64],
        "RGBA8 alpha is preserved"
    );
}

#[test]
fn bind_buffer_range_allows_small_stores_and_copy_restrictions_hold() {
    let mut ctx = context(GlApi::WebGl2);
    let empty = ctx.create_buffer();
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 1, empty, 0, 64);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "an empty uniform buffer may still bind a range"
    );
    assert_eq!(
        ctx.get_indexed_parameter(constants::UNIFORM_BUFFER_BINDING, 1),
        ParameterValue::Int(empty as i32)
    );
    assert_eq!(
        ctx.get_indexed_parameter(constants::UNIFORM_BUFFER_SIZE, 1),
        ParameterValue::Int(64)
    );

    // Draw-time validation rejects a range whose live storage is too small.
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform Block { vec4 tint; };\nout vec4 c;\nvoid main(){ c = tint; }";
    let prog = link(&mut ctx, vs, fs);
    let block = ctx.get_uniform_block_index(prog, "Block");
    ctx.uniform_block_binding(prog, block, 1);
    let tiny = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, tiny);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &[0u8; 8]);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 1, tiny, 0, 16);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 1, tiny, 0, 0);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_VALUE,
        "a zero range size is still invalid"
    );
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 1, tiny, 1, 16);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_VALUE,
        "an unaligned uniform range offset is invalid"
    );
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 1, tiny, 0, usize::MAX);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_VALUE,
        "a wrapped negative range size is invalid"
    );

    // Element-array buffers cannot copy to or from non-element buffers, including via COPYS.
    let element = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[1u8, 2, 3, 4, 5, 6, 7, 8]);
    let other = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, other);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 8]);
    ctx.copy_buffer_sub_data(
        constants::ELEMENT_ARRAY_BUFFER,
        constants::ARRAY_BUFFER,
        0,
        0,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_buffer_sub_data(
        constants::ARRAY_BUFFER,
        constants::ELEMENT_ARRAY_BUFFER,
        0,
        0,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::COPY_READ_BUFFER, element);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, other);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        0,
        4,
    );
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "the underlying element kind still restricts copies"
    );
    let element_dst = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element_dst);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8; 8]);
    ctx.bind_buffer(constants::COPY_READ_BUFFER, element);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, element_dst);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        0,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element_dst);
    let mut copied = [0u8; 4];
    ctx.get_buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &mut copied);
    assert_eq!(copied, [1, 2, 3, 4]);

    // Same-buffer overlapping ranges fail; disjoint copies succeed.
    let shared = ctx.create_buffer();
    ctx.bind_buffer(constants::COPY_READ_BUFFER, shared);
    ctx.buffer_data(constants::COPY_READ_BUFFER, &[10u8, 11, 12, 13, 0, 0, 0, 0]);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, shared);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut data = [0u8; 8];
    ctx.get_buffer_sub_data(constants::COPY_READ_BUFFER, 0, &mut data);
    assert_eq!(data, [10, 11, 12, 13, 10, 11, 12, 13]);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        2,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        0,
        9,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Negative control: unrelated buffers copy freely across non-element targets.
    let array_dst = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, array_dst);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 8]);
    ctx.bind_buffer(constants::COPY_READ_BUFFER, other);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, array_dst);
    ctx.buffer_data(constants::COPY_READ_BUFFER, &[9u8; 8]);
    ctx.copy_buffer_sub_data(
        constants::COPY_READ_BUFFER,
        constants::COPY_WRITE_BUFFER,
        0,
        0,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn combined_texture_units_report_and_address_thirty_two_units() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_IMAGE_UNITS),
        ParameterValue::Int(16)
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_VERTEX_TEXTURE_IMAGE_UNITS),
        ParameterValue::Int(16)
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_COMBINED_TEXTURE_IMAGE_UNITS),
        ParameterValue::Int(32)
    );
    ctx.active_texture(constants::TEXTURE0 + 31);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_parameter(constants::ACTIVE_TEXTURE),
        ParameterValue::Int((constants::TEXTURE0 + 31) as i32)
    );
    ctx.active_texture(constants::TEXTURE0 + 32);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_parameter(constants::ACTIVE_TEXTURE),
        ParameterValue::Int((constants::TEXTURE0 + 31) as i32),
        "a rejected unit leaves ACTIVE_TEXTURE unchanged"
    );

    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    assert_eq!(ctx.bound_textures[31], texture);
    assert_eq!(ctx.bound_textures[0], 0);
    ctx.bind_sampler(31, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_sampler(32, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // A single-stage sampler may name unit 31 and draw from it.
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        out vec2 v_uv;\nvoid main(){ v_uv = a_pos * 0.5 + 0.5;\n\
        gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D u_s;\nin vec2 v_uv;\nout vec4 c;\n\
        void main(){ c = texture(u_s, vec2(0.5)); }";
    let prog = link(&mut ctx, vs, fs);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0, 255, 0, 255]),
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
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let loc = ctx.get_uniform_location(prog, "u_s");
    ctx.uniform1i(loc, 31);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "unit 31 samples");
    assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255]);
    ctx.uniform1i(loc, 32);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_uniform(prog, loc),
        Some(ParameterValue::Int(31)),
        "a rejected sampler unit does not mutate the slot"
    );
}

#[test]
fn matrix_transpose_and_oversized_uniform_arrays_follow_webgl2() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform mat2 m2;\nuniform mat2x3 m23;\nuniform float arr[3];\n\
        uniform vec2 varr[3];\nuniform mat2 marr[2];\nuniform vec2 single;\n\
        out vec4 c;\n\
        void main(){ c = vec4(m2[0][0], m23[0][0], arr[0] + varr[0].x + marr[0][0][0], single.x); }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    let m2 = ctx.get_uniform_location(prog, "m2");
    let m23 = ctx.get_uniform_location(prog, "m23");
    let arr = ctx.get_uniform_location(prog, "arr");
    let varr = ctx.get_uniform_location(prog, "varr");
    let marr = ctx.get_uniform_location(prog, "marr");
    let single = ctx.get_uniform_location(prog, "single");
    let m2_at = uniform_offset(&ctx, prog, "m2");
    let m23_at = uniform_offset(&ctx, prog, "m23");
    let arr_at = uniform_offset(&ctx, prog, "arr");
    let varr_at = uniform_offset(&ctx, prog, "varr");
    let marr_at = uniform_offset(&ctx, prog, "marr");

    ctx.uniform_matrix2fv(m2, true, &[1.0, 3.0, 2.0, 4.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&slots[m2_at..m2_at + 4], &[1.0, 2.0, 3.0, 4.0]);

    ctx.uniform_matrix_2x3fv(m23, true, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&slots[m23_at..m23_at + 6], &[1.0, 3.0, 5.0, 2.0, 4.0, 6.0]);

    ctx.uniform_matrix2fv(m2, false, &[0.0; 3]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.uniform_matrix_2x3fv(m23, false, &[0.0; 5]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Oversized positive-multiple arrays are truncated to the remaining elements.
    ctx.uniform2fv(varr, &[9.0; 6]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1fv(arr, &[1.0, 2.0, 3.0, 4.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&slots[arr_at..arr_at + 3], &[1.0, 2.0, 3.0]);
    assert_eq!(
        &slots[varr_at..varr_at + 6],
        &[9.0; 6],
        "truncating arr must not spill into the next uniform"
    );
    ctx.uniform_matrix2fv(
        marr,
        false,
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let slots = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(
        &slots[marr_at..marr_at + 8],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]
    );

    // Negative controls: non-multiples and empty arrays are INVALID_VALUE; non-array
    // uniforms with more than one element are INVALID_OPERATION.
    ctx.uniform2fv(varr, &[1.0, 2.0, 3.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.uniform1fv(arr, &[]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.uniform_matrix2fv(marr, false, &[0.0; 10]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.uniform2fv(varr, &[1.0, 2.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform2fv(single, &[1.0, 2.0, 3.0, 4.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // WebGL 1 keeps rejecting transpose = true for every matrix form.
    let mut webgl1 = context(GlApi::WebGl1);
    let prog1 = link(
        &mut webgl1,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform mat2 m2;\n\
             void main(){gl_FragColor=vec4(m2[0][0]);}",
    );
    webgl1.use_program(prog1);
    let loc = webgl1.get_uniform_location(prog1, "m2");
    webgl1.uniform_matrix2fv(loc, true, &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(webgl1.get_error(), constants::INVALID_VALUE);
    webgl1.uniform_matrix2fv(loc, false, &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(webgl1.get_error(), constants::NO_ERROR);
}

#[test]
fn inactive_attributes_skip_type_checks_and_draw_buffer_and_discard_rules_hold() {
    let mut ctx = context(GlApi::WebGl2);
    let inactive_vs = "#version 300 es\nprecision highp float;\n\
        in ivec4 p;\nin ivec4 a;\nvoid main(){ gl_Position = vec4(p); }";
    let fs = "#version 300 es\nprecision mediump float;\n\
        out vec4 c;\nvoid main(){ c = vec4(1.0); }";
    let prog = {
        let sh = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(sh, inactive_vs);
        assert!(ctx.compile_shader(sh));
        let fsh = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fsh, fs);
        assert!(ctx.compile_shader(fsh));
        let p = ctx.create_program();
        ctx.attach_shader(p, sh);
        ctx.attach_shader(p, fsh);
        ctx.bind_attrib_location(p, 2, "p");
        ctx.bind_attrib_location(p, 3, "a");
        assert!(ctx.link_program(p), "{}", ctx.get_program_info_log(p));
        p
    };
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.vertex_attrib_i4i(2, 1, 0, 0, 0);
    ctx.vertex_attrib_4f(3, 0.0, 1.0, 0.0, 0.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "an inactive attribute's generic type is ignored"
    );

    let active_vs = "#version 300 es\nprecision highp float;\n\
        in vec4 a_pos;\nin ivec2 a_i;\n\
        void main(){ gl_Position = vec4(a_pos.xy + vec2(float(a_i.x), 0.0) * 0.0, 0.0, 1.0); }";
    let active = link(&mut ctx, active_vs, fs);
    ctx.use_program(active);
    covering_triangle(&mut ctx);
    ctx.vertex_attrib_4f(1, 0.0, 0.0, 0.0, 0.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "an active integer attribute rejects a float generic value"
    );

    // Newly created FBOs default DRAW_BUFFER0 to COLOR_ATTACHMENT0.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER0),
        ParameterValue::Int(constants::COLOR_ATTACHMENT0 as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::DRAW_BUFFER1),
        ParameterValue::Int(constants::NONE as i32)
    );

    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT1, constants::RGBA8);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    let single_out = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float;\n\
             out vec4 c;\nvoid main(){ c = vec4(1.0); }",
    );
    ctx.use_program(single_out);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "RASTERIZER_DISCARD skips fragment output validation"
    );
    ctx.disable(constants::RASTERIZER_DISCARD);

    // Fragment output base types must match the corresponding color attachment class.
    let mrt = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float;\nout vec4 o[2];\n\
             void main(){ o[0] = vec4(1.0, 0.0, 0.0, 1.0);\n\
             o[1] = vec4(0.0, 1.0, 0.0, 1.0); }",
    );
    let fbo_types = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_types);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT1, constants::RGBA8UI);
    ctx.use_program(mrt);
    covering_triangle(&mut ctx);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::NONE]);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let uint_out = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }",
        "#version 300 es\nprecision mediump float;\n\
             out uvec4 c;\nvoid main(){ c = uvec4(1u, 2u, 3u, 4u); }",
    );
    ctx.use_program(uint_out);
    covering_triangle(&mut ctx);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT1]);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0]);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn read_buffer_missing_images_invalidate_and_framebuffer_parameter_rules() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let color = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.read_buffer(constants::BACK);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.read_buffer(constants::COLOR_ATTACHMENT1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let pixels = ctx.read_pixels(0, 0, 1, 1);
    assert!(pixels.is_empty());
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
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
    ctx.copy_tex_image_2d(constants::TEXTURE_2D, 0, constants::RGBA8, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.read_buffer(constants::COLOR_ATTACHMENT0);
    let draw = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, draw);
    attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
    ctx.read_buffer(constants::COLOR_ATTACHMENT1);
    ctx.blit_framebuffer(
        0,
        0,
        1,
        1,
        0,
        0,
        1,
        1,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, draw);
    ctx.draw_buffers(&[constants::NONE]);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
    ctx.blit_framebuffer(
        0,
        0,
        1,
        1,
        0,
        0,
        1,
        1,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "both sides missing an image is a legal no-op"
    );

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[constants::DEPTH_ATTACHMENT]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[constants::STENCIL_ATTACHMENT]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.invalidate_sub_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR_ATTACHMENT0],
        -5,
        -5,
        20,
        20,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[constants::COLOR_ATTACHMENT0 + 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Default framebuffer accepts BACK, and the WebGL 2 attachment queries succeed.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.read_buffer(constants::BACK);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.get_framebuffer_attachment_parameter(
        constants::FRAMEBUFFER,
        constants::BACK,
        constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.get_framebuffer_attachment_parameter(
        constants::FRAMEBUFFER,
        constants::DEPTH,
        constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.get_framebuffer_attachment_parameter(
        constants::FRAMEBUFFER,
        constants::STENCIL,
        constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE
        ),
        ParameterValue::Int(8)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE
        ),
        ParameterValue::Int(8)
    );
    attach_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE
        ),
        ParameterValue::Int(16)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let _ = color;

    // WebGL 1 rejects READ_FRAMEBUFFER and non-zero levels.
    let mut webgl1 = raw_context(GlApi::WebGl1, true, false);
    let fbo1 = webgl1.create_framebuffer();
    webgl1.bind_framebuffer(constants::FRAMEBUFFER, fbo1);
    assert_eq!(
        webgl1.check_framebuffer_status(constants::READ_FRAMEBUFFER),
        0
    );
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    let tex1 = webgl1.create_texture();
    webgl1.bind_texture(constants::TEXTURE_2D, tex1);
    webgl1.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    webgl1.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex1,
        1,
    );
    assert_eq!(webgl1.get_error(), constants::INVALID_VALUE);
    webgl1.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT1,
        constants::TEXTURE_2D,
        tex1,
        0,
    );
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    webgl1.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex1,
        0,
    );
    assert_eq!(webgl1.get_error(), constants::NO_ERROR);
}

#[test]
fn framebuffer_texture_layer_boundaries_and_multisample_depth_stencil() {
    let mut ctx = context(GlApi::WebGl2);
    let tex3d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex3d);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0u8; 4]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex3d,
        0,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    let max_size = match ctx.get_parameter(constants::MAX_3D_TEXTURE_SIZE) {
        ParameterValue::Int(value) => value,
        other => panic!("unexpected MAX_3D_TEXTURE_SIZE {other:?}"),
    };
    let max_levels = (u32::BITS - (max_size as u32).leading_zeros()) as i32;
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex3d,
        max_levels - 1,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex3d,
        max_levels,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex3d,
        0,
        max_size,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Depth and stencil must name the same image.
    let tex_layers = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex_layers);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::DEPTH24_STENCIL8,
        1,
        1,
        2,
        constants::DEPTH_STENCIL,
        constants::UNSIGNED_INT_24_8,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo_layers = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_layers);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        tex_layers,
        0,
        0,
    );
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        tex_layers,
        0,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(tex_layers as i32)
    );
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        tex_layers,
        0,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_UNSUPPORTED
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(tex_layers as i32)
    );

    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage_multisample(
        constants::RENDERBUFFER,
        0,
        constants::DEPTH_STENCIL,
        1,
        1,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.renderbuffer_storage_multisample(
        constants::RENDERBUFFER,
        1,
        constants::DEPTH_STENCIL,
        1,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.renderbuffer_storage_multisample(
        constants::RENDERBUFFER,
        2,
        constants::DEPTH_STENCIL,
        1,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

const FRAMEBUFFER_DEFAULT: u32 = 0x8218;

#[test]
fn sample_coverage_clamps_and_reports_both_queries() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
        ParameterValue::Float(1.0)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
        ParameterValue::Bool(false)
    );

    ctx.sample_coverage(0.375, true);
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
        ParameterValue::Float(0.375)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
        ParameterValue::Bool(true)
    );

    for (input, expected) in [(-1.0, 0.0), (-0.5, 0.0), (1.45, 1.0), (3.5, 1.0)] {
        ctx.sample_coverage(input, false);
        assert_eq!(
            ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
            ParameterValue::Float(expected),
            "input {input}"
        );
    }
    ctx.sample_coverage(f32::NAN, true);
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_VALUE),
        ParameterValue::Float(0.0)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_COVERAGE_INVERT),
        ParameterValue::Bool(true)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn default_framebuffer_attachments_report_default_type_and_sizes() {
    let mut ctx = raw_context(GlApi::WebGl2, true, true);
    for (attachment, components, depth, stencil) in [
        (constants::BACK, [8, 8, 8, 8], 0, 0),
        (constants::DEPTH, [0, 0, 0, 0], 24, 0),
        (constants::STENCIL, [0, 0, 0, 0], 0, 8),
    ] {
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                attachment,
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE
            ),
            ParameterValue::Int(FRAMEBUFFER_DEFAULT as i32),
            "attachment {attachment:#x}"
        );
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                attachment,
                constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
            ),
            ParameterValue::Int(constants::LINEAR as i32)
        );
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                attachment,
                constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
            ),
            ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
        );
        let sizes = [
            constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE,
            constants::FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,
            constants::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,
            constants::FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE,
            constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
            constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE,
        ];
        let expected = [
            components[0],
            components[1],
            components[2],
            components[3],
            depth,
            stencil,
        ];
        for (pname, want) in sizes.iter().zip(expected) {
            assert_eq!(
                ctx.get_framebuffer_attachment_parameter(
                    constants::FRAMEBUFFER,
                    attachment,
                    *pname
                ),
                ParameterValue::Int(want),
                "attachment {attachment:#x} pname {pname:#x}"
            );
        }
    }
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::BACK,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    // Without a stencil buffer the default STENCIL attachment is NONE and not queryable.
    let mut no_stencil = raw_context(GlApi::WebGl2, true, false);
    assert_eq!(
        no_stencil.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::STENCIL,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE
        ),
        ParameterValue::Int(constants::NONE as i32)
    );
    assert_eq!(
        no_stencil.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::STENCIL,
            constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(no_stencil.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn fbo_attachment_negative_queries_follow_object_types() {
    let mut ctx = raw_context(GlApi::WebGl2, true, false);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let rb_depth = attach_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
    );
    let rb_stencil = attach_renderbuffer(
        &mut ctx,
        constants::STENCIL_ATTACHMENT,
        constants::STENCIL_INDEX8,
    );

    // Renderbuffer object types reject texture pnames with INVALID_ENUM.
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    // Different depth and stencil objects make the combined attachment invalid.
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    let _ = (rb_depth, rb_stencil);

    // An unattached color point reports NONE and an empty object name.
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE
        ),
        ParameterValue::Int(constants::NONE as i32)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // A combined depth-stencil attachment has no single component type.
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        rb_depth,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        rb_depth,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(rb_depth as i32)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn state_queries_meet_limits_and_blend_destination_accepts_saturate() {
    let mut ctx = context(GlApi::WebGl2);
    let cube = match ctx.get_parameter(constants::MAX_CUBE_MAP_TEXTURE_SIZE) {
        ParameterValue::Int(value) => value,
        other => panic!("unexpected cube size {other:?}"),
    };
    assert!(cube >= 2048, "cube limit {cube} meets the WebGL 2 floor");
    assert!((cube as u32).is_power_of_two());

    ctx.blend_func(constants::ONE, constants::SRC_ALPHA_SATURATE);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_parameter(constants::BLEND_DST_RGB),
        ParameterValue::Int(constants::SRC_ALPHA_SATURATE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::BLEND_DST_ALPHA),
        ParameterValue::Int(constants::SRC_ALPHA_SATURATE as i32)
    );
    ctx.blend_func_separate(
        constants::ZERO,
        constants::SRC_ALPHA_SATURATE,
        constants::SRC_ALPHA_SATURATE,
        constants::ZERO,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_parameter(constants::BLEND_DST_RGB),
        ParameterValue::Int(constants::SRC_ALPHA_SATURATE as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::BLEND_SRC_ALPHA),
        ParameterValue::Int(constants::SRC_ALPHA_SATURATE as i32)
    );
    ctx.blend_equation_separate(constants::MIN, constants::MAX);
    assert_eq!(
        ctx.get_parameter(constants::BLEND_EQUATION_RGB),
        ParameterValue::Int(constants::MIN as i32)
    );
    assert_eq!(
        ctx.get_parameter(constants::BLEND_EQUATION_ALPHA),
        ParameterValue::Int(constants::MAX as i32)
    );
}

#[test]
fn texture_parameter_defaults_and_integer_levels_report_back() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    for (pname, want) in [
        (constants::TEXTURE_BASE_LEVEL, ParameterValue::Int(0)),
        (constants::TEXTURE_MAX_LEVEL, ParameterValue::Int(1000)),
        (constants::TEXTURE_MIN_LOD, ParameterValue::Float(-1000.0)),
        (constants::TEXTURE_MAX_LOD, ParameterValue::Float(1000.0)),
        (
            constants::TEXTURE_COMPARE_MODE,
            ParameterValue::Int(constants::NONE as i32),
        ),
        (
            constants::TEXTURE_COMPARE_FUNC,
            ParameterValue::Int(constants::LEQUAL as i32),
        ),
        (
            constants::TEXTURE_IMMUTABLE_FORMAT,
            ParameterValue::Bool(false),
        ),
        (constants::TEXTURE_IMMUTABLE_LEVELS, ParameterValue::Int(0)),
        (
            constants::TEXTURE_WRAP_R,
            ParameterValue::Int(constants::REPEAT as i32),
        ),
    ] {
        assert_eq!(
            ctx.get_tex_parameter(constants::TEXTURE_2D, pname),
            want,
            "pname {pname:#x}"
        );
    }
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 3);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 7);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL),
        ParameterValue::Int(3)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL),
        ParameterValue::Int(7)
    );
    assert_eq!(
        ctx.get_tex_parameter(constants::TEXTURE_2D, constants::TEXTURE_COMPARE_MODE),
        ParameterValue::Int(constants::COMPARE_REF_TO_TEXTURE as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn vertex_attrib_i_pointer_limits_types_and_offsets() {
    let mut ctx = context(GlApi::WebGl2);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    for ty in [
        constants::FLOAT,
        constants::HALF_FLOAT,
        constants::INT_2_10_10_10_REV,
        constants::UNSIGNED_INT_2_10_10_10_REV,
        0,
    ] {
        ctx.vertex_attrib_i_pointer(0, 1, ty, 0, 0);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_ENUM,
            "type {ty:#x} must be rejected by vertexAttribIPointer"
        );
    }
    for ty in [
        constants::BYTE,
        constants::UNSIGNED_BYTE,
        constants::SHORT,
        constants::UNSIGNED_SHORT,
        constants::INT,
        constants::UNSIGNED_INT,
    ] {
        ctx.vertex_attrib_i_pointer(0, 2, ty, 0, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "type {ty:#x}");
    }
    // Negative control: vertexAttribPointer still accepts FLOAT.
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 0, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A wrapped negative JS offset arrives larger than any addressable buffer.
    let wrapped = DEFAULT_MAX_MEMORY_BYTES + 4;
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 0, wrapped);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    let webgl1 = context(GlApi::WebGl1);
    let mut webgl1 = webgl1;
    assert_eq!(
        webgl1.get_vertex_attrib(0, constants::VERTEX_ATTRIB_ARRAY_INTEGER),
        None
    );
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    let mut webgl2 = context(GlApi::WebGl2);
    assert_eq!(
        webgl2.get_vertex_attrib(0, constants::VERTEX_ATTRIB_ARRAY_INTEGER),
        Some(ParameterValue::Bool(false))
    );
    assert_eq!(webgl2.get_error(), constants::NO_ERROR);
}

#[test]
fn draws_without_a_linked_program_report_invalid_operation() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements(constants::POINTS, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_arrays_instanced(constants::POINTS, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements_instanced(constants::POINTS, 0, constants::UNSIGNED_BYTE, 0, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_range_elements(constants::POINTS, 0, 1, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let element = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 2]);
    ctx.draw_elements(constants::POINTS, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let vs = "#version 300 es\nprecision highp float;\n\
        in vec2 a_pos;\nvoid main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\nout vec4 color;\n\
        void main(){ color = vec4(1.0, 0.0, 0.0, 1.0); }";
    let program = link(&mut ctx, vs, fs);
    ctx.use_program(program);
    ctx.draw_range_elements(constants::TRIANGLES, 0, 1, 0, constants::FLOAT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.draw_range_elements(0x9999, 0, 1, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.draw_range_elements(constants::TRIANGLES, 1, 0, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.draw_range_elements(constants::TRIANGLES, 0, 1, -1, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.draw_range_elements(constants::TRIANGLES, 0, 1, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn builtin_vertex_inputs_count_as_active_attribs_without_locations() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\n\
        void main(){ gl_Position = vec4(float(gl_VertexID) * 0.1, 0.0, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float;\nout vec4 color;\n\
        void main(){ color = vec4(0.0, 1.0, 0.0, 1.0); }";
    let program = link(&mut ctx, vs, fs);
    assert_eq!(
        ctx.get_program_parameter(program, constants::ACTIVE_ATTRIBUTES),
        Some(1)
    );
    let attribs = ctx.get_active_attribs(program);
    assert_eq!(
        attribs,
        vec![("gl_VertexID".to_string(), 1, constants::INT)]
    );
    assert_eq!(ctx.get_attrib_location(program, "gl_VertexID"), -1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // The built-in takes no vertex attribute slot, so an empty VAO still draws.
    ctx.use_program(program);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let vs_both = "#version 300 es\n\
        void main(){ gl_Position = vec4(float(gl_VertexID + gl_InstanceID), 0.0, 0.0, 1.0); }";
    let both = link(&mut ctx, vs_both, fs);
    assert_eq!(
        ctx.get_program_parameter(both, constants::ACTIVE_ATTRIBUTES),
        Some(2)
    );
    assert_eq!(
        ctx.get_active_attribs(both)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect::<Vec<_>>(),
        vec!["gl_VertexID".to_string(), "gl_InstanceID".to_string()]
    );
    assert_eq!(ctx.get_attrib_location(both, "gl_InstanceID"), -1);
}

#[test]
fn buffer_and_vertex_array_binding_queries_start_and_end_empty() {
    let mut ctx = context(GlApi::WebGl2);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, buffer);
    assert_eq!(
        ctx.get_parameter(constants::ELEMENT_ARRAY_BUFFER_BINDING),
        ParameterValue::Int(buffer as i32)
    );
    ctx.delete_buffer(buffer);
    assert_eq!(
        ctx.get_parameter(constants::ELEMENT_ARRAY_BUFFER_BINDING),
        ParameterValue::Int(0)
    );

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    assert_eq!(
        ctx.get_parameter(constants::VERTEX_ARRAY_BINDING),
        ParameterValue::Int(vao as i32)
    );
    ctx.delete_vertex_array(vao);
    assert_eq!(
        ctx.get_parameter(constants::VERTEX_ARRAY_BINDING),
        ParameterValue::Int(0)
    );
}

#[test]
fn blend_constant_color_scales_source_channels() {
    for api in [GlApi::WebGl1, GlApi::WebGl2] {
        let mut ctx = raw_context(api, false, false);
        ctx.viewport(0, 0, 1, 1);
        let (vs, fs, internal) = if api == GlApi::WebGl1 {
            (
                "void main(){ gl_PointSize = 1.0; gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }",
                "precision mediump float;\nuniform vec4 uColor;\n\
                    void main(){ gl_FragColor = uColor; }",
                constants::RGBA,
            )
        } else {
            (
                "#version 300 es\nprecision highp float;\n\
                    void main(){ gl_PointSize = 1.0; gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }",
                "#version 300 es\nprecision mediump float;\nuniform vec4 uColor;\n\
                    out vec4 fragColor;\nvoid main(){ fragColor = uColor; }",
                constants::RGBA8,
            )
        };
        let prog = link(&mut ctx, vs, fs);
        ctx.use_program(prog);
        let loc = ctx.get_uniform_location(prog, "uColor");
        ctx.uniform4fv(loc, &[1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 4.0 / 255.0]);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            internal,
            1,
            1,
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
        ctx.enable(constants::BLEND);
        ctx.blend_func(constants::CONSTANT_COLOR, constants::ZERO);
        ctx.blend_color(10.0, 1.0, 1.0, 1.0);
        ctx.draw_arrays(constants::POINTS, 0, 1);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![1, 2, 3, 4], "{api:?}");
        let mut out = [0u8; 4];
        assert_eq!(
            ctx.read_pixels_into(
                0,
                0,
                1,
                1,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                &mut out
            ),
            4
        );
        assert_eq!(out, [1, 2, 3, 4], "{api:?}");
    }
}

fn draw_noop_program(ctx: &mut GlContext) -> u32 {
    let (vs, fs) = if ctx.api == GlApi::WebGl2 {
        (
            "#version 300 es\nprecision highp float;\nvoid main(){ gl_Position = vec4(0.0); }",
            "#version 300 es\nprecision mediump float;\nout vec4 fragColor;\n\
                void main(){ fragColor = vec4(0.0); }",
        )
    } else {
        (
            "precision highp float;\nvoid main(){ gl_Position = vec4(0.0); }",
            "precision mediump float;\nvoid main(){ gl_FragColor = vec4(0.0); }",
        )
    };
    link(ctx, vs, fs)
}

#[test]
fn draw_rejects_mismatched_front_back_stencil_settings() {
    let mut ctx = raw_context(GlApi::WebGl2, false, true);
    let prog = draw_noop_program(&mut ctx);
    ctx.use_program(prog);
    ctx.enable(constants::STENCIL_TEST);

    // Masks equal after the 8-bit mask and the draw with count == 0 still validate.
    ctx.stencil_mask_separate(constants::FRONT, 1);
    ctx.stencil_mask_separate(constants::BACK, 0x101);
    ctx.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.stencil_mask_separate(constants::BACK, 0x102);
    ctx.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.stencil_mask(0xFF);

    // Reference values and value masks must match across faces as well.
    ctx.stencil_func_separate(constants::FRONT, constants::ALWAYS, 1, 0xFF);
    ctx.stencil_func_separate(constants::BACK, constants::ALWAYS, 2, 0xFF);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.stencil_func_separate(constants::FRONT, constants::ALWAYS, 1, 0x0F);
    ctx.stencil_func_separate(constants::BACK, constants::ALWAYS, 1, 0xF0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: differing comparison functions with equal ref and masks are legal.
    ctx.stencil_func_separate(constants::FRONT, constants::ALWAYS, 1, 0xFF);
    ctx.stencil_func_separate(constants::BACK, constants::NEVER, 1, 0xFF);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A disabled stencil test ignores the mismatch until it is enabled again.
    ctx.stencil_func_separate(constants::BACK, constants::ALWAYS, 2, 0xFF);
    ctx.disable(constants::STENCIL_TEST);
    ctx.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable(constants::STENCIL_TEST);
    ctx.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.stencil_func(constants::ALWAYS, 1, 0xFF);

    // A default framebuffer without stencil storage never reports the mismatch.
    let mut plain = raw_context(GlApi::WebGl2, false, false);
    let plain_prog = draw_noop_program(&mut plain);
    plain.use_program(plain_prog);
    plain.enable(constants::STENCIL_TEST);
    plain.stencil_mask_separate(constants::FRONT, 1);
    plain.stencil_mask_separate(constants::BACK, 2);
    plain.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(plain.get_error(), constants::NO_ERROR);

    // The same rule follows the bound FBO's stencil attachment.
    let fbo = plain.create_framebuffer();
    plain.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_renderbuffer(&mut plain, constants::COLOR_ATTACHMENT0, constants::RGBA8);
    assert_eq!(
        plain.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    plain.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(plain.get_error(), constants::NO_ERROR);
    attach_renderbuffer(
        &mut plain,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::DEPTH24_STENCIL8,
    );
    assert_eq!(
        plain.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    plain.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(plain.get_error(), constants::INVALID_OPERATION);
    plain.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        0,
    );
    plain.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(plain.get_error(), constants::NO_ERROR);
}

#[test]
fn draw_rejects_two_sampler_types_on_one_texture_unit() {
    let mut ctx = raw_context(GlApi::WebGl2, false, false);
    let vs = "#version 300 es\nprecision highp float;\nvoid main(){ gl_Position = vec4(0.0); }";
    let fs = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D tex2d;\nuniform samplerCube texCube;\nout vec4 fragColor;\n\
        void main(){ fragColor = texture(tex2d, vec2(0.0)) +\n\
            texture(texCube, vec3(0.0, 1.0, 0.0)); }";
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);
    let tex2d_loc = ctx.get_uniform_location(prog, "tex2d");
    let cube_loc = ctx.get_uniform_location(prog, "texCube");

    ctx.active_texture(constants::TEXTURE1);
    let tex2d = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex2d);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.uniform1i(tex2d_loc, 1);
    ctx.uniform1i(cube_loc, 1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // The conflict rejects even when a texture unit has no bound textures.
    ctx.uniform1i(tex2d_loc, 2);
    ctx.uniform1i(cube_loc, 2);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: distinct units for distinct sampler types are valid.
    ctx.uniform1i(tex2d_loc, 0);
    ctx.uniform1i(cube_loc, 1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Negative control: two sampler2D uniforms on one unit are valid.
    let same_fs = "#version 300 es\nprecision highp float;\n\
        uniform sampler2D a;\nuniform sampler2D b;\nout vec4 fragColor;\n\
        void main(){ fragColor = texture(a, vec2(0.0)) + texture(b, vec2(0.0)); }";
    let same = link(&mut ctx, vs, same_fs);
    ctx.use_program(same);
    let a_loc = ctx.get_uniform_location(same, "a");
    let b_loc = ctx.get_uniform_location(same, "b");
    ctx.uniform1i(a_loc, 0);
    ctx.uniform1i(b_loc, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

fn encode_indices(values: &[u32], ty: u32) -> Vec<u8> {
    match ty {
        constants::UNSIGNED_BYTE => values.iter().map(|&value| value as u8).collect(),
        constants::UNSIGNED_SHORT => values
            .iter()
            .flat_map(|&value| (value as u16).to_le_bytes())
            .collect(),
        _ => values
            .iter()
            .flat_map(|&value| value.to_le_bytes())
            .collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_tf_indexed_case(
    ctx: &mut GlContext,
    prog: u32,
    vbo: u32,
    ebo: u32,
    primitive: u32,
    begin_mode: u32,
    ty: u32,
    values: &[u32],
    expected: &[f32],
) {
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 0, 0);
    let indices = encode_indices(values, ty);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &indices);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(
        constants::TRANSFORM_FEEDBACK_BUFFER,
        expected.len().max(1) * 4 + 64,
    );
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(begin_mode);
    let count = match ty {
        constants::UNSIGNED_BYTE => indices.len(),
        constants::UNSIGNED_SHORT => indices.len() / 2,
        _ => indices.len() / 4,
    };
    assert!(ctx.read_indices(ty, 0, count), "read indices");
    ctx.draw_scratch_indices(
        PrimitiveMode::from_gl(primitive).expect("primitive"),
        0,
        1,
        false,
    );
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "primitive {primitive:#x}"
    );
    ctx.end_transform_feedback();
    ctx.disable(constants::RASTERIZER_DISCARD);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    let got = read_tf_floats(ctx, out, expected.len());
    assert_eq!(got, expected, "primitive {primitive:#x}");
}

fn tf_points_draw(ctx: &mut GlContext, prog: u32, count: i32, read_floats: usize) -> Vec<f32> {
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, read_floats * 4 + 64);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, count);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    ctx.disable(constants::RASTERIZER_DISCARD);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    read_tf_floats(ctx, out, read_floats)
}

fn assert_floats_close(got: &[f32], want: &[f32]) {
    assert_eq!(got.len(), want.len(), "got {got:?} want {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() <= 1e-6, "got {got:?} want {want:?}");
    }
}

#[test]
fn webgl2_primitive_restart_resets_each_primitive_mode() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in float a_id;\nout float out_id;\n\
        void main(){ out_id = a_id; gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_id"], constants::SEPARATE_ATTRIBS);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let ids: Vec<u8> = (0..10u32)
        .flat_map(|value| (value as f32).to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &ids);
    let ebo = ctx.create_buffer();
    let restart = 0xFFu32;
    let cases: [(&[u32], u32, u32, &[f32]); 7] = [
        (
            &[0, restart, 1, restart, restart, 2, restart],
            constants::POINTS,
            constants::POINTS,
            &[0.0, 1.0, 2.0],
        ),
        (
            &[0, restart, 1, 2, restart, 3, 4, 5, restart, 6],
            constants::LINES,
            constants::LINES,
            &[1.0, 2.0, 3.0, 4.0],
        ),
        (
            &[0, restart, 1, 2, restart, 3, 4, 5],
            constants::LINE_STRIP,
            constants::LINES,
            &[1.0, 2.0, 3.0, 4.0, 4.0, 5.0],
        ),
        (
            &[0, 1, restart, 2, 3, 4, restart, 5],
            constants::LINE_LOOP,
            constants::LINES,
            &[0.0, 1.0, 1.0, 0.0, 2.0, 3.0, 3.0, 4.0, 4.0, 2.0],
        ),
        (
            &[0, 1, restart, 2, 3, 4, restart, 5, 6, 7, 0],
            constants::TRIANGLES,
            constants::TRIANGLES,
            &[2.0, 3.0, 4.0, 5.0, 6.0, 7.0],
        ),
        (
            &[0, 1, 2, restart, 3, 4, 5, restart, 6, 7],
            constants::TRIANGLE_STRIP,
            constants::TRIANGLES,
            &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
        ),
        (
            &[0, 1, 2, restart, 3, 4, 5, restart, 6, 7, 8, 9],
            constants::TRIANGLE_FAN,
            constants::TRIANGLES,
            &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 6.0, 8.0, 9.0],
        ),
    ];
    for (values, primitive, begin_mode, expected) in cases {
        run_tf_indexed_case(
            &mut ctx,
            prog,
            vbo,
            ebo,
            primitive,
            begin_mode,
            constants::UNSIGNED_BYTE,
            values,
            expected,
        );
    }
}

#[test]
fn webgl2_primitive_restart_sentinels_match_index_width() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in float a_id;\nout float out_id;\n\
        void main(){ out_id = a_id; gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_id"], constants::SEPARATE_ATTRIBS);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let ids: Vec<u8> = (0..4u32)
        .flat_map(|value| (value as f32).to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &ids);
    let ebo = ctx.create_buffer();
    for (ty, restart) in [
        (constants::UNSIGNED_BYTE, 0xFFu32),
        (constants::UNSIGNED_SHORT, 0xFFFFu32),
        (constants::UNSIGNED_INT, u32::MAX),
    ] {
        run_tf_indexed_case(
            &mut ctx,
            prog,
            vbo,
            ebo,
            constants::POINTS,
            constants::POINTS,
            ty,
            &[0, restart, 1, restart, restart, 2, restart],
            &[0.0, 1.0, 2.0],
        );
    }
    // A restart sentinel beyond the vertex buffer must not fail draw bounds validation.
    let small = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, small);
    let ids: Vec<u8> = (0..3u32)
        .flat_map(|value| (value as f32).to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &ids);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 0, 0);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    for (ty, restart) in [
        (constants::UNSIGNED_BYTE, 0xFFu32),
        (constants::UNSIGNED_SHORT, 0xFFFFu32),
        (constants::UNSIGNED_INT, u32::MAX),
    ] {
        let indices = encode_indices(&[0, restart, 1, restart, 2], ty);
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &indices);
        let count = match ty {
            constants::UNSIGNED_BYTE => indices.len(),
            constants::UNSIGNED_SHORT => indices.len() / 2,
            _ => indices.len() / 4,
        } as i32;
        ctx.draw_elements(constants::POINTS, count, ty, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "type {ty:#x}");
        ctx.draw_elements_instanced(constants::POINTS, count, ty, 0, 1);
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "instanced type {ty:#x}"
        );
        ctx.draw_range_elements(constants::POINTS, 0, 2, count, ty, 0);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "range type {ty:#x}");
    }
    // Negative control: a non-sentinel out-of-range unsigned int still fails bounds validation.
    let indices = encode_indices(&[0, 0xFFFF_FFFE], constants::UNSIGNED_INT);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &indices);
    ctx.draw_elements(constants::POINTS, 2, constants::UNSIGNED_INT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

fn points_program(ctx: &mut GlContext) -> u32 {
    let (vs, fs) = if ctx.api == GlApi::WebGl2 {
        (
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){ gl_PointSize = 1.0; gl_Position = vec4(a_pos, 0.0, 1.0); }",
            "#version 300 es\nprecision mediump float;\nout vec4 fragColor;\n\
             void main(){ fragColor = vec4(1.0, 0.0, 0.0, 1.0); }",
        )
    } else {
        (
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){ gl_PointSize = 1.0; gl_Position = vec4(a_pos, 0.0, 1.0); }",
            "precision mediump float;\n\
             void main(){ gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }",
        )
    };
    link(ctx, vs, fs)
}

fn render_indexed_point(ctx: &mut GlContext) -> bool {
    let prog = points_program(ctx);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut vertices = Vec::new();
    for _ in 0..256u32 {
        vertices.extend_from_slice(&0.0f32.to_le_bytes());
        vertices.extend_from_slice(&0.0f32.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 0, 0);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    let indices = vec![0xFFu8; 256];
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &indices);
    ctx.use_program(prog);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::POINTS, 1, constants::UNSIGNED_BYTE, 255);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.read_pixels(0, 0, 8, 8)
        .chunks_exact(4)
        .any(|pixel| pixel[0] != 0)
}

#[test]
fn webgl1_does_not_enable_fixed_index_primitive_restart() {
    let mut webgl1 = context(GlApi::WebGl1);
    assert!(
        render_indexed_point(&mut webgl1),
        "WebGL 1 must draw index 0xFF as a normal vertex"
    );
    let mut webgl2 = context(GlApi::WebGl2);
    assert!(
        !render_indexed_point(&mut webgl2),
        "WebGL 2 must treat index 0xFF as a restart sentinel"
    );
}

#[test]
fn packed_2_10_10_10_vertex_attributes_unpack_and_normalize() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in vec4 a_packed;\nout vec4 out_data;\n\
        void main(){ out_data = a_packed; gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_data"], constants::SEPARATE_ATTRIBS);
    let words = [0xE000_03FFu32, 0x9FF8_03FFu32];
    let data: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &data);
    ctx.enable_vertex_attrib_array(0);

    ctx.vertex_attrib_pointer(0, 4, constants::UNSIGNED_INT_2_10_10_10_REV, false, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 2, 8);
    assert_eq!(
        got,
        vec![1023.0, 0.0, 512.0, 3.0, 1023.0, 512.0, 511.0, 2.0],
        "packed unsigned words must unpack at the tight 4-byte default stride"
    );

    ctx.vertex_attrib_pointer(0, 4, constants::UNSIGNED_INT_2_10_10_10_REV, true, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 2, 8);
    let want = [
        1.0f32,
        0.0,
        512.0 / 1023.0,
        1.0,
        1.0,
        512.0 / 1023.0,
        511.0 / 1023.0,
        2.0 / 3.0,
    ];
    assert_floats_close(&got, &want);

    ctx.vertex_attrib_pointer(0, 4, constants::INT_2_10_10_10_REV, false, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 2, 8);
    assert_eq!(
        got,
        vec![-1.0, 0.0, -512.0, -1.0, -1.0, -512.0, 511.0, -2.0],
        "packed signed words must sign-extend all four fields"
    );

    ctx.vertex_attrib_pointer(0, 4, constants::INT_2_10_10_10_REV, true, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 2, 8);
    let want = [-1.0 / 511.0, 0.0, -1.0, -1.0, -1.0 / 511.0, -1.0, 1.0, -1.0];
    assert_floats_close(&got, &want);

    // A 4-component packed pointer can feed a vec2 or vec3 shader input; extra lanes drop.
    let vs2 = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in vec2 a_packed;\nout vec2 out_data;\n\
        void main(){ out_data = a_packed; gl_Position = vec4(0.0); }";
    let prog2 = tf_program(&mut ctx, vs2, &["out_data"], constants::SEPARATE_ATTRIBS);
    ctx.vertex_attrib_pointer(0, 4, constants::UNSIGNED_INT_2_10_10_10_REV, false, 0, 0);
    let got = tf_points_draw(&mut ctx, prog2, 2, 4);
    assert_eq!(got, vec![1023.0, 0.0, 1023.0, 512.0]);

    let vs3 = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in vec3 a_packed;\nout vec3 out_data;\n\
        void main(){ out_data = a_packed; gl_Position = vec4(0.0); }";
    let prog3 = tf_program(&mut ctx, vs3, &["out_data"], constants::SEPARATE_ATTRIBS);
    let got = tf_points_draw(&mut ctx, prog3, 2, 6);
    assert_eq!(got, vec![1023.0, 0.0, 512.0, 1023.0, 512.0, 511.0]);
}

#[test]
fn normalized_uint32_and_int32_attributes_use_f64_conversion() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = "#version 300 es\nprecision highp float;\n\
        layout(location = 0) in float a_v;\nout float out_data;\n\
        void main(){ out_data = a_v; gl_Position = vec4(0.0); }";
    let prog = tf_program(&mut ctx, vs, &["out_data"], constants::SEPARATE_ATTRIBS);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.enable_vertex_attrib_array(0);

    let unsigned = [0x510E_C240u32, u32::MAX, 0, 1];
    let bytes: Vec<u8> = unsigned
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    ctx.vertex_attrib_pointer(0, 1, constants::UNSIGNED_INT, true, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 4, 4);
    let want: Vec<f32> = unsigned
        .iter()
        .map(|&value| (f64::from(value) / f64::from(u32::MAX)) as f32)
        .collect();
    assert_ne!(
        want[0],
        (unsigned[0] as f32) / (u32::MAX as f32),
        "test value must separate f64 from lossy f32 division"
    );
    assert_eq!(got, want);

    // Negative control: without normalization the raw uint32 values are supplied.
    ctx.vertex_attrib_pointer(0, 1, constants::UNSIGNED_INT, false, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 4, 4);
    let raw: Vec<f32> = unsigned.iter().map(|&value| value as f32).collect();
    assert_eq!(got, raw);

    let signed = [i32::MIN, i32::MAX, -1, 0];
    let bytes: Vec<u8> = signed
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    ctx.vertex_attrib_pointer(0, 1, constants::INT, true, 0, 0);
    let got = tf_points_draw(&mut ctx, prog, 4, 4);
    let want: Vec<f32> = signed
        .iter()
        .map(|&value| (f64::from(value) / f64::from(i32::MAX)).max(-1.0) as f32)
        .collect();
    assert_eq!(got, want);
}

#[test]
fn discard_reference_and_test_match_under_balanced_vrs() {
    use crate::shader::ir::GlApi;
    let vs = "precision highp float;\nattribute vec2 a_pos;\nattribute vec4 a_color;\n\
        varying vec4 color;\nvoid main(){ color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let test_fs = "precision mediump float;\nvarying vec4 color;\nvoid main (void)\n{\n\
        bool toDiscard = false;\n\
        if(color.r > 0.75) toDiscard = true;\n\
        else if(color.g > 0.75) toDiscard = true;\n\
        else if(color.b > 0.75) toDiscard = true;\n\
        if (toDiscard) discard;\n\
        gl_FragColor = color;\n}";
    let ref_fs = "precision mediump float;\nvarying vec4 color;\nvoid main (void)\n{\n\
        if(color.r > 0.75 || color.g > 0.75 || color.b > 0.75)\n\
        gl_FragColor = vec4(0.0, 0.0, 0.0, 0.0);\n\
        else\n        gl_FragColor = color;\n}";
    let corner = |x: f32, y: f32| {
        let r = 0.5 - 0.25 * (x + y);
        let g = (x + 1.0) * 0.5;
        let b = (y + 1.0) * 0.5;
        [x, y, r, g, b]
    };
    let corners = [
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(-1.0, 1.0),
        corner(1.0, 1.0),
    ];
    let mut results = Vec::new();
    for fs in [ref_fs, test_fs] {
        let mut ctx = GlContext::new(ContextConfig {
            width: 128,
            height: 128,
            api: GlApi::WebGl1,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("ctx");
        ctx.set_quality(GlQuality::balanced());
        let prog = link(&mut ctx, vs, fs);
        ctx.use_program(prog);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut bytes = Vec::new();
        for v in corners {
            for value in v {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 20, 0);
        ctx.enable_vertex_attrib_array(0);
        ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 20, 8);
        ctx.enable_vertex_attrib_array(1);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        results.push(ctx.read_pixels(0, 0, 128, 128));
    }
    let mut biggest = 0i32;
    let mut covered = 0usize;
    for (a, b) in results[0].chunks_exact(4).zip(results[1].chunks_exact(4)) {
        if a[3] != 0 {
            covered += 1;
        }
        for channel in 0..4 {
            biggest = biggest.max((i32::from(a[channel]) - i32::from(b[channel])).abs());
        }
    }
    assert!(
        covered > 1000,
        "threshold square produced no covered pixels"
    );
    assert!(
        results[0].chunks_exact(4).any(|p| p[3] == 0),
        "square must cross the discard threshold"
    );
    assert!(
        biggest <= 1,
        "balanced-quad sampling shifted a shader branch beyond rounding: {biggest}"
    );
}

#[test]
fn webgl1_draw_buffers_missing_outputs_and_broadcast_are_checked() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("WEBGL_draw_buffers");
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let mut attachments = Vec::new();
    for i in 0..4u32 {
        attachments.push(attach_renderbuffer(
            &mut ctx,
            constants::COLOR_ATTACHMENT0 + i,
            constants::RGBA8,
        ));
    }
    ctx.draw_buffers(&[
        constants::COLOR_ATTACHMENT0,
        constants::COLOR_ATTACHMENT1,
        constants::COLOR_ATTACHMENT2,
        constants::COLOR_ATTACHMENT3,
    ]);
    covering_triangle(&mut ctx);
    let vs = "precision highp float;\nattribute vec2 a_pos;\n\
        void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let no_write = "#extension GL_EXT_draw_buffers : require\nvoid main(){}";
    let red = "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";
    let red_ext = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\n\
        void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";
    let uniform_ext = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\n\
        uniform vec4 u;\nvoid main(){gl_FragColor=u;}";
    let draw = |ctx: &mut GlContext, fs: &str, mask: [bool; 4]| -> (u32, Vec<Vec<u8>>) {
        let prog = link(ctx, vs, fs);
        ctx.use_program(prog);
        ctx.color_mask(mask[0], mask[1], mask[2], mask[3]);
        ctx.clear_color(0.0, 1.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let err = ctx.get_error();
        ctx.color_mask(true, true, true, true);
        let mut pixels = Vec::new();
        for i in 0..4u32 {
            ctx.read_buffer(constants::COLOR_ATTACHMENT0 + i);
            pixels.push(ctx.read_pixels(1, 1, 1, 1));
        }
        (err, pixels)
    };

    let (err, pixels) = draw(&mut ctx, no_write, [true; 4]);
    assert_eq!(err, constants::INVALID_OPERATION, "no-write shader");
    assert!(pixels.iter().all(|p| p == &[0, 255, 0, 255]));

    let (err, _) = draw(&mut ctx, red, [true; 4]);
    assert_eq!(
        err,
        constants::INVALID_OPERATION,
        "un-broadcast gl_FragColor leaves buffers 1..3 missing"
    );
    let (err, _) = draw(&mut ctx, red, [false; 4]);
    assert_eq!(err, constants::NO_ERROR, "full color mask disables outputs");
    let (err, _) = draw(&mut ctx, red, [false, true, false, false]);
    assert_eq!(
        err,
        constants::INVALID_OPERATION,
        "partial color mask still validates missing outputs"
    );

    let (err, pixels) = draw(&mut ctx, red_ext, [true; 4]);
    assert_eq!(err, constants::NO_ERROR, "broadcast with extension");
    assert!(
        pixels.iter().all(|p| p == &[255, 0, 0, 255]),
        "gl_FragColor must broadcast to every active draw buffer: {pixels:?}"
    );
    let (err, pixels) = draw(&mut ctx, uniform_ext, [true; 4]);
    assert_eq!(err, constants::NO_ERROR, "uniform-backed broadcast");
    assert!(
        pixels.iter().all(|p| p == &[0, 0, 0, 0]),
        "default-zero uniform broadcasts as transparent black: {pixels:?}"
    );

    // On the default framebuffer a no-write shader still lacks an output for BACK.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let no_write_fb = link(&mut ctx, vs, no_write);
    ctx.use_program(no_write_fb);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "no-write shader on the default framebuffer"
    );
    // Negative control: gl_FragColor fills the single BACK output without error.
    let red_fb = link(&mut ctx, vs, red);
    ctx.use_program(red_fb);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn vertex_id_large_count_sweep_fits_the_per_call_cap() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = draw_noop_program(&mut ctx);
    ctx.use_program(prog);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.draw_arrays(constants::POINTS, 0, 2048 * 2048);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "a 2048x2048 gl_VertexID point sweep must not hit OUT_OF_MEMORY"
    );
    let over = (crate::gl::draw::MAX_DRAW_VERTICES + 1) as i32;
    ctx.draw_arrays(constants::POINTS, 0, over);
    assert_eq!(
        ctx.get_error(),
        constants::OUT_OF_MEMORY,
        "a draw past the per-call vertex cap is still refused"
    );
}

#[test]
fn native_32bit_integer_pipeline_preserves_full_word_bits() {
    let mut ctx = context(GlApi::WebGl2);

    // 1. Flat varying transport, bitcasts, 32-bit unsigned ops, texelFetch and RGBA32UI readback.
    let vs = r#"#version 300 es
precision highp float;
precision highp int;
in vec2 a_pos;
in uvec4 a_bits;
flat out uvec4 v_bits;
void main() {
    v_bits = a_bits;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}"#;
    let fs = r#"#version 300 es
precision highp float;
precision highp int;
uniform highp usampler2D u_tex;
uniform uint u_add;
flat in uvec4 v_bits;
out uvec4 fragColor;
void main() {
    uvec4 fetched = texelFetch(u_tex, ivec2(0, 0), 0);
    uint cast_rt = floatBitsToUint(uintBitsToFloat(v_bits.z));
    uint half_bits = packHalf2x16(vec2(1.5, -2.0));
    uint div_u = (0x80000000u + u_add) / 2u;
    fragColor = uvec4(v_bits.x + fetched.x, cast_rt, half_bits, div_u ^ v_bits.w);
}"#;
    let prog = link(&mut ctx, vs, fs);
    ctx.use_program(prog);

    let src_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, src_tex);
    let mut tex_bytes = Vec::with_capacity(16);
    for w in [0x0000_0001u32, 0x8000_0000, 0xffff_ffff, 0x1234_5678] {
        tex_bytes.extend_from_slice(&w.to_le_bytes());
    }
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32UI,
        1,
        1,
        constants::RGBA_INTEGER,
        constants::UNSIGNED_INT,
        Some(&tex_bytes),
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
    let u_tex = ctx.get_uniform_location(prog, "u_tex");
    let u_add = ctx.get_uniform_location(prog, "u_add");
    ctx.uniform1i(u_tex, 0);
    ctx.uniform_1uiv(u_add, &[4]);
    assert_eq!(ctx.get_uniform(prog, u_add), Some(ParameterValue::Uint(4)));

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let rb = attach_renderbuffer(&mut ctx, constants::COLOR_ATTACHMENT0, constants::RGBA32UI);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_buffer_uiv(constants::COLOR, 0, &[0, 0, 0, 0]);

    covering_triangle(&mut ctx);
    let loc_bits = ctx.get_attrib_location(prog, "a_bits") as u32;
    ctx.disable_vertex_attrib_array(loc_bits);
    ctx.vertex_attrib_i4ui(loc_bits, 0x7fff_ffff, 0xffff_ffff, 0x7fc0_1234, 0xdead_beef);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let read = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA_INTEGER, constants::UNSIGNED_INT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let words: Vec<u32> = read
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    // 0x7fffffff + 1 wraps to 0x80000000; 1.5 -> 0x3e00 and -2.0 -> 0xc000 in f16.
    assert_eq!(
        words,
        vec![
            0x8000_0000u32,
            0x7fc0_1234u32,
            0xc000_3e00u32,
            0x4000_0002u32 ^ 0xdead_beefu32,
        ]
    );
    let _ = rb;

    // 2. Transform feedback captures full 32-bit signed and unsigned integers without rounding.
    let tf_vs = r#"#version 300 es
precision highp float;
precision highp int;
in ivec2 a_i;
in uvec2 a_u;
flat out ivec2 v_i;
flat out uvec2 v_u;
void main() {
    v_i = ivec2(a_i.x + 1, -a_i.y);
    v_u = uvec2(a_u.x ^ 0xffff0000u, bitfieldExtract(a_u.y, 4, 24));
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}"#;
    let tf_fs = r#"#version 300 es
precision highp float;
out vec4 c;
void main() { c = vec4(1.0); }"#;
    let vs_id = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs_id, tf_vs);
    assert!(
        ctx.compile_shader(vs_id),
        "{}",
        ctx.get_shader_info_log(vs_id)
    );
    let fs_id = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs_id, tf_fs);
    assert!(
        ctx.compile_shader(fs_id),
        "{}",
        ctx.get_shader_info_log(fs_id)
    );
    let tf_prog = ctx.create_program();
    ctx.attach_shader(tf_prog, vs_id);
    ctx.attach_shader(tf_prog, fs_id);
    ctx.transform_feedback_varyings(
        tf_prog,
        vec!["v_i".to_string(), "v_u".to_string()],
        constants::INTERLEAVED_ATTRIBS,
    );
    assert!(
        ctx.link_program(tf_prog),
        "{}",
        ctx.get_program_info_log(tf_prog)
    );
    ctx.use_program(tf_prog);
    let loc_i = ctx.get_attrib_location(tf_prog, "a_i") as u32;
    let loc_u = ctx.get_attrib_location(tf_prog, "a_u") as u32;
    ctx.disable_vertex_attrib_array(loc_i);
    ctx.disable_vertex_attrib_array(loc_u);
    ctx.vertex_attrib_i4i(loc_i, i32::MAX, i32::MIN, 0, 0);
    ctx.vertex_attrib_i4ui(loc_u, 0x1234_5678, 0xfedc_ba98, 0, 0);

    let tf_buf = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, tf_buf);
    ctx.buffer_data(constants::TRANSFORM_FEEDBACK_BUFFER, &[0u8; 16]);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, tf_buf);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    ctx.end_transform_feedback();
    ctx.disable(constants::RASTERIZER_DISCARD);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let mut out_bytes = [0u8; 16];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut out_bytes);
    let tf_words: Vec<u32> = out_bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(
        tf_words,
        vec![
            0x8000_0000u32,
            0x8000_0000u32,
            0x1234_5678u32 ^ 0xffff_0000u32,
            (0xfedc_ba98u32 >> 4) & 0x00ff_ffffu32,
        ]
    );
}
