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
    let first = f32::from_le_bytes([int_data[0], int_data[1], int_data[2], int_data[3]]);
    assert_eq!(first, -1.0);
    let uint_data = &ctx.renderbuffers.get(&color2).expect("uint rb").data;
    let first = f32::from_le_bytes([uint_data[0], uint_data[1], uint_data[2], uint_data[3]]);
    assert_eq!(first, 1.0);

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
    let mut data = Vec::new();
    for color in [[1.0f32, 0.0, 0.0, 1.0], [0.0f32, 1.0, 0.0, 1.0]] {
        for value in color {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 16, 8);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 255]);

    ctx.bind_buffer_range(constants::UNIFORM_BUFFER, 0, ubo, 16, 16);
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
