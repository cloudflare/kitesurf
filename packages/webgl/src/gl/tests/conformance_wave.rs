// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focused conformance tests for attachment formats, blits, and draw/uniform validation.

use super::*;

/// Creates a single-color-attachment FBO backed by a freshly specified renderbuffer.
fn renderbuffer_fbo(ctx: &mut GlContext, format: u32, size: i32) -> (u32, u32) {
    let renderbuffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, renderbuffer);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, format, size, size);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "storage {format:#x}");
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        renderbuffer,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE,
        "format {format:#x}"
    );
    (fbo, renderbuffer)
}

/// Reads one renderbuffer pixel back from the synced RGBA f32 attachment plane.
fn synced_rgba32f(ctx: &mut GlContext, fbo: u32, renderbuffer: u32) -> [f32; 4] {
    ctx.sync_framebuffer(fbo);
    let data = &ctx
        .renderbuffers
        .get(&renderbuffer)
        .expect("renderbuffer")
        .data;
    assert!(data.len() >= 16, "renderbuffer has no f32 pixel");
    let mut px = [0.0f32; 4];
    for (slot, bytes) in px.iter_mut().zip(data.chunks_exact(4)) {
        *slot = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    px
}

#[test]
fn renderbuffer_storage_keeps_wide_formats_and_quantizes_packed() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.enable_extension("WEBGL_render_shared_exponent");
    let renderbuffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, renderbuffer);
    for format in [
        constants::R11F_G11F_B10F,
        constants::RGB9_E5,
        constants::RGB10_A2,
        constants::RGB10_A2UI,
        constants::RGB8I,
        constants::RGB8UI,
        constants::RGB16I,
        constants::RGB16UI,
        constants::RGB32I,
        constants::RGB32UI,
    ] {
        ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "format {format:#x}");
        let rb = ctx.renderbuffers.get(&renderbuffer).expect("renderbuffer");
        assert!(rb.is_float, "format {format:#x} must use wide storage");
        assert_eq!(rb.data.len(), 2 * 2 * 16, "format {format:#x} bytes");
        assert_eq!(rb.internal_fmt, format);
        assert_eq!(
            ctx.attachment_color_format(&Attachment::Renderbuffer { id: renderbuffer }),
            ColorFormat::Rgba32F,
            "format {format:#x} must import as RGBA32F"
        );
    }
    // Negative controls: the 8-bit normalized formats stay narrow RGBA8 planes.
    for format in [constants::R8, constants::RG8, constants::RGBA8] {
        ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let rb = ctx.renderbuffers.get(&renderbuffer).expect("renderbuffer");
        assert!(!rb.is_float, "format {format:#x} must stay narrow");
        assert_eq!(rb.data.len(), 2 * 2 * 4);
    }
    // Multisample storage uses the same wide-format table.
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 1, constants::RGB10_A2, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let rb = ctx.renderbuffers.get(&renderbuffer).expect("renderbuffer");
    assert!(rb.is_float);
    assert_eq!(rb.data.len(), 16);

    let clear_wide = |ctx: &mut GlContext, format: u32, color: [f32; 4]| -> [f32; 4] {
        let (fbo, renderbuffer) = renderbuffer_fbo(ctx, format, 1);
        if format == constants::RGB10_A2UI {
            ctx.clear_buffer_uiv(
                constants::COLOR,
                0,
                &[
                    color[0].max(0.0) as u32,
                    color[1].max(0.0) as u32,
                    color[2].max(0.0) as u32,
                    color[3].max(0.0) as u32,
                ],
            );
        } else {
            ctx.clear_color(color[0], color[1], color[2], color[3]);
            ctx.clear(constants::COLOR_BUFFER_BIT);
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "clear {format:#x}");
        synced_rgba32f(ctx, fbo, renderbuffer)
    };

    let rgb10_a2 = clear_wide(&mut ctx, constants::RGB10_A2, [1.0, 0.5, 0.25, 0.5]);
    assert!((rgb10_a2[0] - 1.0).abs() < 1e-6);
    assert!((rgb10_a2[1] - 512.0f32 / 1023.0).abs() < 1e-6);
    assert!((rgb10_a2[2] - 256.0f32 / 1023.0).abs() < 1e-6);
    assert!((rgb10_a2[3] - 2.0f32 / 3.0).abs() < 1e-6);

    let rgb10_a2ui = clear_wide(&mut ctx, constants::RGB10_A2UI, [-1.0, 500.25, 2000.0, 5.0]);
    assert_eq!(rgb10_a2ui.map(f32::to_bits), [0, 500, 1023, 3]);

    let r11f = clear_wide(
        &mut ctx,
        constants::R11F_G11F_B10F,
        [-1.0, 1.0 / 3.0, 2.0, 0.0],
    );
    assert_eq!(r11f[0], 0.0);
    assert!(r11f[1] != 1.0 / 3.0, "11-bit float must round 1/3");
    assert!((r11f[1] - 1.0 / 3.0).abs() < 0.002);
    assert_eq!(r11f[2], 2.0);
    assert_eq!(r11f[3], 1.0);

    let rgb9 = clear_wide(&mut ctx, constants::RGB9_E5, [-1.0, 0.5, 0.25, 0.0]);
    assert_eq!(rgb9, [0.0, 0.5, 0.25, 1.0]);

    let clear_narrow = |ctx: &mut GlContext, format: u32, color: [f32; 4]| -> [u8; 4] {
        let (fbo, renderbuffer) = renderbuffer_fbo(ctx, format, 1);
        ctx.clear_color(color[0], color[1], color[2], color[3]);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.sync_framebuffer(fbo);
        let data = &ctx
            .renderbuffers
            .get(&renderbuffer)
            .expect("renderbuffer")
            .data;
        [data[0], data[1], data[2], data[3]]
    };
    assert_eq!(
        clear_narrow(&mut ctx, constants::R8, [0.25, 0.5, 0.75, 0.5]),
        [64, 0, 0, 255]
    );
    assert_eq!(
        clear_narrow(&mut ctx, constants::RG8, [0.25, 0.5, 0.75, 0.5]),
        [64, 128, 0, 255]
    );
    assert_eq!(
        clear_narrow(&mut ctx, constants::RGB8, [0.25, 0.5, 0.75, 0.5]),
        [64, 128, 191, 255]
    );
}

#[test]
fn layered_integer_fbo_preserves_integer_texture_format() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, texture);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::R32I,
        2,
        2,
        2,
        constants::RED_INTEGER,
        constants::INT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut initial_layer0 = vec![0.0f32; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&texture)
        .expect("array texture")
        .copy_layer_rgba32f_flipped(0, 0, &mut initial_layer0));
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        texture,
        0,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_buffer_iv(constants::COLOR, 0, &[-85, 0, 0, 0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let stored = ctx.textures.get(&texture).expect("array texture");
    assert_eq!(stored.level_format(0, 0), Some(TexFormat::R32I));
    assert_eq!(stored.level_depth(0, 0), 2);
    let mut layer1 = vec![0.0f32; 2 * 2 * 4];
    assert!(stored.copy_layer_rgba32f_flipped(0, 1, &mut layer1));
    assert_eq!(
        layer1[0..4].iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        vec![(-85i32) as u32, 0, 0, 1]
    );
    let mut layer0 = vec![9.0f32; 2 * 2 * 4];
    assert!(stored.copy_layer_rgba32f_flipped(0, 0, &mut layer0));
    assert_eq!(layer0, initial_layer0, "layer 0 was rewritten");
}

#[test]
fn blit_framebuffer_masks_channels_and_validates_types() {
    let mut ctx = context(GlApi::WebGl2);

    // MRT destination: both active draw buffers receive the blit and become dirty.
    let source = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, source);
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
    let source_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, source_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        source,
        0,
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    let destinations: Vec<u32> = (0..2)
        .map(|_| {
            let texture = ctx.create_texture();
            ctx.bind_texture(constants::TEXTURE_2D, texture);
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
            texture
        })
        .collect();
    let destination_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, destination_fbo);
    for (index, texture) in destinations.iter().enumerate() {
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0 + index as u32,
            constants::TEXTURE_2D,
            *texture,
            0,
        );
    }
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, source_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, destination_fbo);
    ctx.blit_framebuffer(
        0,
        0,
        2,
        2,
        0,
        0,
        2,
        2,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let dst = ctx.framebuffers.get(&destination_fbo).expect("destination");
    for index in 0..2 {
        assert_eq!(
            dst.fbo_dirty_mask & (1u8 << index),
            1u8 << index,
            "draw buffer {index} was not marked dirty"
        );
        let plane = dst.target.colors[index].as_ref().expect("color plane");
        let rgba = plane.read_rgba(0).map(|v| (v * 255.0).round() as u8);
        assert_eq!(rgba, [255, 0, 0, 255], "draw buffer {index}");
    }

    // Source pixel for destination format-adjustment checks.
    let narrow_source = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, narrow_source);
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
    let narrow_source_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, narrow_source_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        narrow_source,
        0,
    );
    ctx.clear_color(0.25, 0.5, 0.75, 0.5);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, narrow_source_fbo);

    for (format, expected) in [
        (constants::R8, vec![64u8, 0, 0, 255]),
        (constants::RG8, vec![64, 128, 0, 255]),
        (constants::RGB565, vec![66, 130, 189, 255]),
    ] {
        let (destination, _) = renderbuffer_fbo(&mut ctx, format, 1);
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, narrow_source_fbo);
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, destination);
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
        let fbo = ctx.framebuffers.get(&destination).expect("destination");
        match fbo.target.colors[0].as_ref().expect("destination plane") {
            ColorPlane::Rgba8(bytes) => assert_eq!(&bytes.bytes[..4], &expected[..]),
            other => panic!("format {format:#x} gave unexpected plane: {other:?}"),
        }
    }

    let (destination, _) = renderbuffer_fbo(&mut ctx, constants::RGB10_A2, 1);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, narrow_source_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, destination);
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
    let fbo = ctx.framebuffers.get(&destination).expect("destination");
    let rgba = match fbo.target.colors[0].as_ref().expect("destination plane") {
        ColorPlane::Rgba32F(values) => [values[0], values[1], values[2], values[3]],
        other => panic!("RGB10_A2 gave unexpected plane: {other:?}"),
    };
    let quantize = |value: f32, bits: u32| -> f32 {
        let max = ((1u32 << bits) - 1) as f32;
        (value.clamp(0.0, 1.0) * max).round() / max
    };
    assert_eq!(rgba[0], quantize(64.0 / 255.0, 10));
    assert_eq!(rgba[1], quantize(128.0 / 255.0, 10));
    assert_eq!(rgba[2], quantize(191.0 / 255.0, 10));
    assert_eq!(rgba[3], quantize(128.0 / 255.0, 2));

    // WebGL 2 format compatibility: integer blits require NEAREST and matching classes.
    let (signed, _) = renderbuffer_fbo(&mut ctx, constants::R32I, 1);
    let (unsigned, _) = renderbuffer_fbo(&mut ctx, constants::RGBA8UI, 1);
    let (normalized, _) = renderbuffer_fbo(&mut ctx, constants::RGBA8, 1);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, signed);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, signed);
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
        constants::LINEAR,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, signed);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, normalized);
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

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, signed);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, unsigned);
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

    // Negative control: matching integer classes blit with NEAREST.
    let (signed_dst, _) = renderbuffer_fbo(&mut ctx, constants::R32I, 1);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, signed);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, signed_dst);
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
}

#[test]
fn vertex_attrib_pointer_validates_stride_offset_and_webgl1_types() {
    let mut ctx = context(GlApi::WebGl1);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 256, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, -1, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    for ty in [
        constants::INT,
        constants::UNSIGNED_INT,
        constants::HALF_FLOAT,
        constants::INT_2_10_10_10_REV,
        constants::UNSIGNED_INT_2_10_10_10_REV,
    ] {
        ctx.vertex_attrib_pointer(0, 4, ty, false, 0, 0);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM, "type {ty:#x}");
    }
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 10, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::ARRAY_BUFFER, 0);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Negative control: WebGL 2 accepts aligned integer/half-float attributes.
    let mut ctx2 = context(GlApi::WebGl2);
    let buffer = ctx2.create_buffer();
    ctx2.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx2.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    assert_eq!(ctx2.get_error(), constants::NO_ERROR);
    ctx2.vertex_attrib_pointer(0, 2, constants::HALF_FLOAT, false, 4, 0);
    assert_eq!(ctx2.get_error(), constants::NO_ERROR);
    ctx2.vertex_attrib_pointer(0, 3, constants::INT, false, 12, 0);
    assert_eq!(ctx2.get_error(), constants::NO_ERROR);
    ctx2.vertex_attrib_pointer(0, 4, constants::INT_2_10_10_10_REV, true, 4, 0);
    assert_eq!(ctx2.get_error(), constants::NO_ERROR);
    ctx2.vertex_attrib_pointer(0, 2, constants::INT_2_10_10_10_REV, true, 4, 0);
    assert_eq!(ctx2.get_error(), constants::INVALID_OPERATION);
    ctx2.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 2);
    assert_eq!(ctx2.get_error(), constants::INVALID_OPERATION);
    ctx2.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 256, 0);
    assert_eq!(ctx2.get_error(), constants::INVALID_VALUE);
}

#[test]
fn draw_elements_validates_before_zero_count_and_oom() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.draw_elements(constants::TRIANGLES, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements_instanced(constants::TRIANGLES, 0, constants::UNSIGNED_BYTE, 0, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let element_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 2, 3, 4, 5]);
    ctx.draw_elements(constants::TRIANGLES, 0, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements(constants::TRIANGLES, i32::MAX, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements(constants::TRIANGLES, 1, constants::UNSIGNED_SHORT, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements(constants::TRIANGLES, 0, constants::UNSIGNED_SHORT, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_elements(constants::TRIANGLES, 0, constants::FLOAT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    let mut webgl1 = context(GlApi::WebGl1);
    let element_buffer = webgl1.create_buffer();
    webgl1.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, element_buffer);
    webgl1.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8; 16]);
    webgl1.draw_elements(constants::TRIANGLES, 0, constants::UNSIGNED_INT, 0);
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    webgl1.enable_extension("OES_element_index_uint");
    webgl1.draw_elements(constants::TRIANGLES, 0, constants::UNSIGNED_INT, 0);
    assert_eq!(webgl1.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn uniform_setters_and_bind_attrib_location_validate_errors() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nuniform float u_f;\nuniform vec3 u_v;\n\
             uniform int u_i;\nuniform uint u_u;\nuniform bool u_b;\nuniform bvec2 u_bv;\n\
             uniform sampler2D u_s;\nuniform float u_arr[2];\nout vec4 fragColor;\n\
             void main(){fragColor=vec4(u_f+u_v.x,float(u_i)+float(u_u),\
             u_b?1.0:0.0,u_arr[0]+u_arr[1]+(u_bv.x?1.0:0.0)+\
             texture(u_s,vec2(0.5)).x);}",
    );
    ctx.bind_attrib_location(prog, 0, "gl_Position");
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert!(ctx
        .programs
        .get(&prog)
        .expect("program")
        .bound_attribs
        .iter()
        .all(|(name, _)| name != "gl_Position"));

    let u_f = ctx.get_uniform_location(prog, "u_f");
    let u_v = ctx.get_uniform_location(prog, "u_v");
    let u_i = ctx.get_uniform_location(prog, "u_i");
    let u_u = ctx.get_uniform_location(prog, "u_u");
    let u_b = ctx.get_uniform_location(prog, "u_b");
    let u_bv = ctx.get_uniform_location(prog, "u_bv");
    let u_s = ctx.get_uniform_location(prog, "u_s");
    let u_arr0 = ctx.get_uniform_location(prog, "u_arr");
    let u_arr1 = ctx.get_uniform_location(prog, "u_arr[1]");
    assert!([u_f, u_v, u_i, u_u, u_b, u_bv, u_s, u_arr0, u_arr1]
        .iter()
        .all(|location| *location >= 0));

    // A null location is a silent no-op even without a current program.
    ctx.uniform1f(u_f, 1.0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform1f(-1, 5.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.use_program(prog);
    ctx.uniform1i(u_s, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.get_uniform(prog, u_s), Some(ParameterValue::Int(3)));
    ctx.uniform1i(u_s, -1);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.uniform1i(u_s, MAX_TEXTURE_UNITS as i32);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.get_uniform(prog, u_s),
        Some(ParameterValue::Int(3)),
        "an invalid sampler unit must not mutate the slot"
    );
    ctx.uniform1f(u_s, 1.0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_1uiv(u_s, &[0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.uniform1f(u_i, 1.0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform1i(u_f, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_1uiv(u_f, &[1]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform2f(u_v, 1.0, 2.0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform3fv(u_v, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform1fv(u_f, &[1.0, 2.0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_matrix4fv(u_v, false, &[0.0; 16]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_matrix2fv(u_v, false, &[0.0; 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Booleans and bvecs accept both int and float setters; arrays use remaining slots.
    ctx.uniform1f(u_b, 1.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1i(u_b, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform2f(u_bv, 1.0, 0.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform2iv(u_bv, &[0, 1]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1fv(u_arr0, &[1.0, 2.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1fv(u_arr1, &[1.0, 2.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_uniform(prog, u_arr1),
        Some(ParameterValue::Float(1.0))
    );
    ctx.uniform1f(u_f, 2.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform3f(u_v, 1.0, 2.0, 3.0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1i(u_i, 7);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform_1uiv(u_u, &[9]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.get_uniform(prog, u_f), Some(ParameterValue::Float(2.0)));
    assert_eq!(ctx.get_uniform(prog, u_i), Some(ParameterValue::Int(7)));
    assert_eq!(ctx.get_uniform(prog, u_u), Some(ParameterValue::Uint(9)));
}

#[test]
fn conformance2_transform_feedback_one_output_flow() {
    let mut ctx = context(GlApi::WebGl2);
    let in_data: [f32; 12] = [
        1.0, 2.0, 3.0, 4.0, 2.0, 4.0, 8.0, 16.0, 0.75, 0.5, 0.25, 0.0,
    ];
    let in_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, in_buffer);
    let input_bytes: Vec<u8> = in_data.iter().flat_map(|v| v.to_le_bytes()).collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &input_bytes);
    let out_add = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out_add);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 48);
    let vs_src = r#"#version 300 es
in vec4 in_data;
out vec4 out_add;
out vec4 out_mul;
void main(void) {
    out_add = in_data + vec4(2.0, 3.0, 4.0, 5.0);
    out_mul = in_data * vec4(2.0, 3.0, 4.0, 5.0);
}"#;
    let fs_src = r#"#version 300 es
precision mediump float;
out vec4 out_color;
void main(void) {
    out_color = vec4(1.0, 1.0, 1.0, 1.0);
}"#;
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, vs_src);
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, fs_src);
    assert!(ctx.compile_shader(fs));
    let program = ctx.create_program();
    ctx.attach_shader(program, vs);
    ctx.attach_shader(program, fs);
    ctx.bind_attrib_location(program, 0, "in_data");
    ctx.transform_feedback_varyings(program, vec!["out_add".into()], constants::SEPARATE_ATTRIBS);
    assert!(ctx.link_program(program));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.use_program(program);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_vertex_attrib_array(0);
    ctx.bind_buffer(constants::ARRAY_BUFFER, in_buffer);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out_add);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.pause_transform_feedback();
    let program2 = link(&mut ctx, "#version 300 es\nprecision mediump float;\nlayout(location=0) in vec2 p;void main(){gl_Position=vec4(p,0.0,1.0);}", "#version 300 es\nprecision mediump float;\nout vec4 c;void main(){c=vec4(1.0);}");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.use_program(program);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.resume_transform_feedback();
    ctx.use_program(program2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.current_program, Some(program));
    assert!(!ctx.delete_transform_feedback(tf));
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_arrays(constants::POINTS, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.disable(constants::RASTERIZER_DISCARD);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, 0);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out_add);
    let mut bytes = vec![0u8; 48];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    let values: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    assert_eq!(
        values,
        vec![3.0, 5.0, 7.0, 9.0, 4.0, 7.0, 12.0, 21.0, 2.75, 3.5, 4.25, 5.0]
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn unwritten_transform_feedback_outputs_default_to_zero() {
    let mut ctx = context(GlApi::WebGl2);
    let expected_add = [
        3.0, 5.0, 7.0, 9.0, 4.0, 7.0, 12.0, 21.0, 2.75, 3.5, 4.25, 5.0,
    ];
    for flag in [1, 0] {
        let in_data: [f32; 12] = [
            1.0, 2.0, 3.0, 4.0, 2.0, 4.0, 8.0, 16.0, 0.75, 0.5, 0.25, 0.0,
        ];
        let in_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, in_buffer);
        let input_bytes: Vec<u8> = in_data.iter().flat_map(|v| v.to_le_bytes()).collect();
        ctx.buffer_data(constants::ARRAY_BUFFER, &input_bytes);
        let out_buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out_buffer);
        ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 48);
        let vs_src = r#"#version 300 es
in vec4 in_data;
uniform int flag;
out vec4 out_data;
void main(void) {
    if (flag > 0) {
        out_data = in_data + vec4(2.0, 3.0, 4.0, 5.0);
    }
}"#;
        let fs_src = r#"#version 300 es
precision mediump float;
out vec4 out_color;
void main(void) {
    out_color = vec4(1.0, 1.0, 1.0, 1.0);
}"#;
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, vs_src);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, fs_src);
        assert!(ctx.compile_shader(fs));
        let program = ctx.create_program();
        ctx.attach_shader(program, vs);
        ctx.attach_shader(program, fs);
        ctx.bind_attrib_location(program, 0, "in_data");
        ctx.transform_feedback_varyings(
            program,
            vec!["out_data".into()],
            constants::SEPARATE_ATTRIBS,
        );
        assert!(ctx.link_program(program));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.use_program(program);
        let loc = ctx.get_uniform_location(program, "flag");
        assert!(loc >= 0);
        ctx.uniform1i(loc, flag);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tf = ctx.create_transform_feedback();
        ctx.enable_vertex_attrib_array(0);
        ctx.bind_buffer(constants::ARRAY_BUFFER, in_buffer);
        ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
        ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
        ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out_buffer);
        ctx.enable(constants::RASTERIZER_DISCARD);
        ctx.begin_transform_feedback(constants::POINTS);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.draw_arrays(constants::POINTS, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.end_transform_feedback();
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.disable(constants::RASTERIZER_DISCARD);
        ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, 0);
        ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out_buffer);
        let mut bytes = vec![0u8; 48];
        ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
        let values: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        if flag > 0 {
            assert_eq!(values, expected_add);
        } else {
            assert_eq!(
                values,
                vec![0.0; 12],
                "unwritten output must default to zero"
            );
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
}

#[test]
fn active_uniform_reflection_reports_types_and_sizes() {
    let types: &[(&str, &str, &str, u32, i32)] = &[
        ("float", "", "highp", GlType::Float.gl_enum(), 1),
        ("vec2", "", "highp", GlType::Vec2.gl_enum(), 1),
        ("vec3", "", "highp", GlType::Vec3.gl_enum(), 1),
        ("vec4", "", "highp", GlType::Vec4.gl_enum(), 1),
        ("int", "", "highp", GlType::Int.gl_enum(), 1),
        ("ivec2", "", "highp", GlType::IVec2.gl_enum(), 1),
        ("ivec3", "", "highp", GlType::IVec3.gl_enum(), 1),
        ("ivec4", "", "highp", GlType::IVec4.gl_enum(), 1),
        ("uint", "", "highp", GlType::UInt.gl_enum(), 1),
        ("uvec2", "", "highp", GlType::UVec2.gl_enum(), 1),
        ("uvec3", "", "highp", GlType::UVec3.gl_enum(), 1),
        ("uvec4", "", "highp", GlType::UVec4.gl_enum(), 1),
        ("bool", "", "", GlType::Bool.gl_enum(), 1),
        ("bvec2", "", "", GlType::BVec2.gl_enum(), 1),
        ("bvec3", "", "", GlType::BVec3.gl_enum(), 1),
        ("bvec4", "", "", GlType::BVec4.gl_enum(), 1),
        ("mat2", "", "highp", GlType::Mat2.gl_enum(), 1),
        ("mat3", "", "highp", GlType::Mat3.gl_enum(), 1),
        ("mat4", "", "highp", GlType::Mat4.gl_enum(), 1),
        ("mat2x3", "", "highp", GlType::Mat2x3.gl_enum(), 1),
        ("mat2x4", "", "highp", GlType::Mat2x4.gl_enum(), 1),
        ("mat3x2", "", "highp", GlType::Mat3x2.gl_enum(), 1),
        ("mat3x4", "", "highp", GlType::Mat3x4.gl_enum(), 1),
        ("mat4x2", "", "highp", GlType::Mat4x2.gl_enum(), 1),
        ("mat4x3", "", "highp", GlType::Mat4x3.gl_enum(), 1),
        ("sampler2D", "", "highp", GlType::Sampler2D.gl_enum(), 1),
        ("sampler3D", "", "highp", GlType::Sampler3D.gl_enum(), 1),
        ("samplerCube", "", "highp", GlType::SamplerCube.gl_enum(), 1),
        (
            "sampler2DShadow",
            "",
            "highp",
            GlType::Sampler2DShadow.gl_enum(),
            1,
        ),
        (
            "sampler2DArray",
            "",
            "highp",
            GlType::Sampler2DArray.gl_enum(),
            1,
        ),
        (
            "sampler2DArrayShadow",
            "",
            "highp",
            GlType::Sampler2DArrayShadow.gl_enum(),
            1,
        ),
        (
            "samplerCubeShadow",
            "",
            "highp",
            GlType::SamplerCubeShadow.gl_enum(),
            1,
        ),
        ("isampler2D", "", "highp", GlType::ISampler2D.gl_enum(), 1),
        ("isampler3D", "", "highp", GlType::ISampler3D.gl_enum(), 1),
        (
            "isamplerCube",
            "",
            "highp",
            GlType::ISamplerCube.gl_enum(),
            1,
        ),
        (
            "isampler2DArray",
            "",
            "highp",
            GlType::ISampler2DArray.gl_enum(),
            1,
        ),
        ("usampler2D", "", "highp", GlType::USampler2D.gl_enum(), 1),
        ("usampler3D", "", "highp", GlType::USampler3D.gl_enum(), 1),
        (
            "usamplerCube",
            "",
            "highp",
            GlType::USamplerCube.gl_enum(),
            1,
        ),
        (
            "usampler2DArray",
            "",
            "highp",
            GlType::USampler2DArray.gl_enum(),
            1,
        ),
    ];
    let mut ctx = context(GlApi::WebGl2);
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, "#version 300 es\nvoid main(){gl_Position=vec4(0.0);}");
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    let program = ctx.create_program();
    ctx.attach_shader(program, vs);
    ctx.attach_shader(program, fs);
    let getter = |decl: &str| -> &'static str {
        match decl {
            "float" | "int" | "uint" | "bool" => {
                if decl == "float" {
                    "uniformValue"
                } else {
                    "float(uniformValue)"
                }
            }
            "vec2" | "vec3" | "vec4" | "ivec2" | "ivec3" | "ivec4" | "uvec2" | "uvec3"
            | "uvec4" | "bvec2" | "bvec3" | "bvec4" => {
                if decl.starts_with('v') {
                    "uniformValue.x"
                } else {
                    "float(uniformValue.x)"
                }
            }
            s if s.starts_with("mat") => "float(uniformValue[0][0])",
            _ => "float(textureSize(uniformValue,0).r)",
        }
    };
    for &(decl, post, prec, want_type, want_size) in types {
        let g = getter(decl);
        let frag = format!("#version 300 es\nuniform {prec} {decl} uniformValue{post};\nlayout(location=0) out mediump vec4 fragColor;\nvoid main(void){{fragColor=vec4({g});}}");
        ctx.shader_source(fs, &frag);
        assert!(
            ctx.compile_shader(fs),
            "{decl}: {}",
            ctx.get_shader_info_log(fs)
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "{decl} compile");
        assert!(
            ctx.link_program(program),
            "{decl}: {}",
            ctx.get_program_info_log(program)
        );
        let indices = ctx
            .get_uniform_indices(program, &["uniformValue".into()])
            .expect("uniform indices");
        assert_ne!(indices[0], constants::INVALID_INDEX, "{decl}: inactive");
        assert_eq!(
            ctx.get_active_uniforms(program, &indices, constants::UNIFORM_TYPE),
            Some(vec![want_type as i32]),
            "{decl} type"
        );
        assert_eq!(
            ctx.get_active_uniforms(program, &indices, constants::UNIFORM_SIZE),
            Some(vec![want_size]),
            "{decl} size"
        );
        assert_eq!(
            ctx.get_active_uniforms(program, &indices, constants::UNIFORM_IS_ROW_MAJOR),
            Some(vec![0]),
            "{decl} row major"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "{decl}");
    }
}

#[test]
fn integer_varyings_capture_exact_lanes_and_array_elements() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in highp ivec2 a_i;
layout(location = 1) in highp uint a_u;
flat out highp int v_i;
flat out highp ivec2 v_arr[3];
flat out highp uint v_u;
void main() {
    v_i = a_i.x;
    v_arr[0] = ivec2(0);
    v_arr[1] = a_i;
    v_arr[2] = ivec2(0);
    v_u = a_u;
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}"#;
    let fs = r#"#version 300 es
precision mediump float;
out vec4 c;
void main() { c = vec4(1.0); }"#;
    let vs_id = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs_id, vs);
    let compiled = ctx.compile_shader(vs_id);
    let log = ctx.get_shader_info_log(vs_id).to_string();
    assert!(compiled, "{log}");
    let fs_id = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs_id, fs);
    let compiled = ctx.compile_shader(fs_id);
    let log = ctx.get_shader_info_log(fs_id).to_string();
    assert!(compiled, "{log}");
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs_id);
    ctx.attach_shader(prog, fs_id);
    ctx.transform_feedback_varyings(
        prog,
        vec!["v_i".into(), "v_arr[1]".into(), "v_u".into()],
        constants::INTERLEAVED_ATTRIBS,
    );
    assert!(ctx.link_program(prog));
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 0),
        Some(("v_i".to_string(), constants::INT, 1))
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 1),
        Some(("v_arr[1]".to_string(), GlType::IVec2.gl_enum(), 1))
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 2),
        Some(("v_u".to_string(), constants::UNSIGNED_INT, 1))
    );

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let int_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, int_buffer);
    let ints: [i32; 2] = [-12345, 6789];
    let int_bytes: Vec<u8> = ints.iter().flat_map(|v| v.to_le_bytes()).collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &int_bytes);
    ctx.vertex_attrib_i_pointer(0, 2, constants::INT, 0, 0);
    ctx.enable_vertex_attrib_array(0);
    let uint_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, uint_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &42u32.to_le_bytes());
    ctx.vertex_attrib_i_pointer(1, 1, constants::UNSIGNED_INT, 0, 0);
    ctx.enable_vertex_attrib_array(1);

    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 16);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, 0);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.use_program(prog);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    let mut bytes = [0u8; 16];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    let words: Vec<i32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| i32::from_le_bytes(*b))
        .collect();
    assert_eq!(words, vec![-12345, -12345, 6789, 42]);
}

#[test]
fn transform_feedback_relinks_and_rejects_empty_varyings() {
    let mut ctx = context(GlApi::WebGl2);
    let vs_src = r#"#version 300 es
in vec4 in_data;
out vec4 out_add;
out vec4 out_mul;
void main(void) {
    out_add = in_data + vec4(2.0, 3.0, 4.0, 5.0);
    out_mul = in_data * vec4(2.0, 3.0, 4.0, 5.0);
}"#;
    let fs_src = r#"#version 300 es
precision mediump float;
out vec4 out_color;
void main(void) { out_color = vec4(1.0, 1.0, 1.0, 1.0); }"#;
    let mk = |ctx: &mut GlContext, varyings: &[&str], mode: u32| {
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, vs_src);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, fs_src);
        assert!(ctx.compile_shader(fs));
        let p = ctx.create_program();
        ctx.attach_shader(p, vs);
        ctx.attach_shader(p, fs);
        ctx.bind_attrib_location(p, 0, "in_data");
        let names: Vec<String> = varyings.iter().map(|s| (*s).to_string()).collect();
        ctx.transform_feedback_varyings(p, names, mode);
        assert!(ctx.link_program(p));
        (p, fs)
    };
    let (prog, fs) = mk(
        &mut ctx,
        &["out_add", "out_mul"],
        constants::SEPARATE_ATTRIBS,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(2)
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 0),
        Some(("out_add".to_string(), GlType::Vec4.gl_enum(), 1))
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 1),
        Some(("out_mul".to_string(), GlType::Vec4.gl_enum(), 1))
    );
    assert_eq!(ctx.get_transform_feedback_varying(prog, 2), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Calling transformFeedbackVaryings does not change the linked layout until relink.
    ctx.transform_feedback_varyings(prog, vec!["out_mul".into()], constants::SEPARATE_ATTRIBS);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(2)
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 0),
        Some(("out_add".to_string(), GlType::Vec4.gl_enum(), 1))
    );
    assert!(ctx.link_program(prog));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(1)
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 0),
        Some(("out_mul".to_string(), GlType::Vec4.gl_enum(), 1))
    );
    assert_eq!(ctx.get_transform_feedback_varying(prog, 1), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    // Recompiling the fragment shader and relinking restores two varyings.
    ctx.shader_source(fs, fs_src);
    assert!(ctx.compile_shader(fs));
    ctx.transform_feedback_varyings(
        prog,
        vec!["out_add".into(), "out_mul".into()],
        constants::SEPARATE_ATTRIBS,
    );
    assert!(ctx.link_program(prog));
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(2)
    );

    // A program with no varyings cannot begin transform feedback.
    let (empty, _) = mk(&mut ctx, &[], constants::SEPARATE_ATTRIBS);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    let buf = ctx.create_buffer();
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    ctx.use_program(empty);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.use_program(0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.delete_transform_feedback(tf);
    ctx.delete_buffer(buf);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn shader_state_query_transform_feedback_case() {
    let mut ctx = context(GlApi::WebGl2);
    let vs_src = "#version 300 es\nout highp vec4 tfOutput2withLongName;\nvoid main (void)\n{\n gl_Position = vec4(0.0);\n tfOutput2withLongName = vec4(0.0);\n}\n";
    let fs_src = "#version 300 es\nlayout(location = 0) out highp vec4 fragColor;\nvoid main (void)\n{\n fragColor = vec4(0.0);\n}\n";
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    let prog = ctx.create_program();
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_BUFFER_MODE),
        Some(constants::INTERLEAVED_ATTRIBS as i32)
    );
    ctx.shader_source(vs, vs_src);
    ctx.shader_source(fs, fs_src);
    assert!(ctx.compile_shader(vs));
    assert!(ctx.compile_shader(fs));
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    for mode in [constants::SEPARATE_ATTRIBS, constants::INTERLEAVED_ATTRIBS] {
        ctx.transform_feedback_varyings(
            prog,
            vec!["gl_Position".into(), "tfOutput2withLongName".into()],
            mode,
        );
        assert!(ctx.link_program(prog));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(
            ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_BUFFER_MODE),
            Some(mode as i32)
        );
    }
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(2)
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 0),
        Some(("gl_Position".to_string(), GlType::Vec4.gl_enum(), 1))
    );
    assert_eq!(
        ctx.get_transform_feedback_varying(prog, 1),
        Some((
            "tfOutput2withLongName".to_string(),
            GlType::Vec4.gl_enum(),
            1
        ))
    );
    assert_eq!(ctx.get_transform_feedback_varying(prog, 2), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn uniform_uint_setters_enforce_gles3_type_table() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
in vec4 in_data;
out vec4 out_data;
void main() { out_data = in_data; gl_Position = vec4(0.0); }"#;
    let fs = r#"#version 300 es
precision highp float;
uniform vec4 vec4_v;
uniform ivec4 ivec4_f;
uniform uvec4 uvec4_f;
uniform sampler2D sampler_f;
uniform bool b;
uniform bvec2 bv;
out vec4 c;
void main() { c = vec4(1.0); }"#;
    let p = link(&mut ctx, vs, fs);
    ctx.use_program(p);
    let vec4_v = ctx.get_uniform_location(p, "vec4_v");
    let ivec4_f = ctx.get_uniform_location(p, "ivec4_f");
    let uvec4_f = ctx.get_uniform_location(p, "uvec4_f");
    let sampler_f = ctx.get_uniform_location(p, "sampler_f");
    let b = ctx.get_uniform_location(p, "b");
    let bv = ctx.get_uniform_location(p, "bv");
    assert!([vec4_v, ivec4_f, uvec4_f, sampler_f, b, bv]
        .iter()
        .all(|&loc| loc >= 0));

    // `uniform*ui`/`uiv` must reject float/vec and signed int/ivec uniforms.
    ctx.uniform_1uiv(vec4_v, &[1]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_4uiv(vec4_v, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_1uiv(ivec4_f, &[1]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_4uiv(ivec4_f, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_1uiv(sampler_f, &[0]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative controls: uint/uvec uniforms accept uint setters only.
    ctx.uniform_1uiv(uvec4_f, &[1]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform_4uiv(uvec4_f, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_uniform(p, uvec4_f),
        Some(ParameterValue::Uints(vec![1, 2, 3, 4]))
    );
    ctx.uniform4iv(uvec4_f, &[1, 2, 3, 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.uniform4iv(ivec4_f, &[-1, -2, -3, -4]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.uniform1i(sampler_f, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.get_uniform(p, sampler_f), Some(ParameterValue::Int(2)));

    // GLES 3.0 §2.11.4: bool/bvec accept `uniform*ui`/`uiv` with nonzero -> true.
    ctx.uniform_1uiv(b, &[7]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.get_uniform(p, b), Some(ParameterValue::Bool(true)));
    ctx.uniform_1uiv(b, &[0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.get_uniform(p, b), Some(ParameterValue::Bool(false)));
    ctx.uniform_2uiv(bv, &[5, 0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_uniform(p, bv),
        Some(ParameterValue::BoolArray(vec![true, false]))
    );
    // Signed and float setters still accept bool/bvec.
    ctx.uniform2iv(bv, &[0, 9]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_uniform(p, bv),
        Some(ParameterValue::BoolArray(vec![false, true]))
    );
}

#[test]
fn integer_varying_encoding_matches_the_vm_lane_model() {
    let mut ctx = context(GlApi::WebGl2);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, 12);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, 0);
    let layout = TfLayout {
        mode: TfBufferMode::Interleaved,
        varyings: vec![
            TfVaryingInfo {
                name: "v_u".into(),
                ty: constants::UNSIGNED_INT,
                size: 1,
                clip_float: 5,
                components: 1,
                is_int: true,
            },
            TfVaryingInfo {
                name: "v_i".into(),
                ty: constants::INT,
                size: 1,
                clip_float: 6,
                components: 1,
                is_int: true,
            },
            TfVaryingInfo {
                name: "v_b".into(),
                ty: GlType::Bool.gl_enum(),
                size: 1,
                clip_float: 7,
                components: 1,
                is_int: true,
            },
        ],
        interleaved_floats: 3,
    };
    let mut tf = TfObject::default();
    tf.bindings[0] = TfBinding {
        buffer: out,
        offset: 0,
        size: None,
    };
    let clip = [
        0.0f32,
        0.0,
        0.0,
        0.0,
        0.0,
        f32::from_bits((-1i32) as u32),
        f32::from_bits(i32::MIN as u32),
        f32::from_bits(u32::MAX),
    ];
    let written = capture_primitives(
        &crate::gl::transform_feedback::TfStream {
            draw_mode: PrimitiveMode::Points,
            vertex_count: 1,
            instance_count: 1,
            clip_verts: &clip,
            clip_stride: 8,
        },
        &layout,
        &mut tf,
        &mut ctx.buffers,
    );
    assert_eq!(written, 1);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, out);
    let mut bytes = [0u8; 12];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    assert_eq!(words, vec![u32::MAX, i32::MIN as u32, 1]);
}
