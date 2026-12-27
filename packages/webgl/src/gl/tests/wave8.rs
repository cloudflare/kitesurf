// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
fn renderbuffer_storage_limits_match_advertised_max_size() {
    let mut ctx = context(GlApi::WebGl2);
    let max_size = match ctx.get_parameter(constants::MAX_RENDERBUFFER_SIZE) {
        ParameterValue::Int(value) => value as u32,
        other => panic!("unexpected max renderbuffer size: {other:?}"),
    };
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(
        constants::RENDERBUFFER,
        constants::RGBA4,
        max_size as i32,
        1,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.renderbuffer_storage(
        constants::RENDERBUFFER,
        constants::RGBA4,
        max_size as i32 + 1,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE, "storage width");
    ctx.renderbuffer_storage(
        constants::RENDERBUFFER,
        constants::RGBA4,
        1,
        max_size as i32 + 1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE, "storage height");
    ctx.renderbuffer_storage_multisample(
        constants::RENDERBUFFER,
        4,
        constants::RGBA4,
        max_size as i32 + 1,
        1,
    );
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_VALUE,
        "multisample width"
    );
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 5, constants::RGBA4, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION, "samples");
}

#[test]
fn blit_framebuffer_rejects_depth_stencil_format_mismatch() {
    let mut ctx = context(GlApi::WebGl2);
    let make_fbo = |ctx: &mut GlContext, depth_stencil: u32| -> u32 {
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        attach_test_renderbuffer(ctx, constants::COLOR_ATTACHMENT0, constants::RGBA8, 4, 4);
        attach_test_renderbuffer(
            ctx,
            constants::DEPTH_STENCIL_ATTACHMENT,
            depth_stencil,
            4,
            4,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        fbo
    };
    let src = make_fbo(&mut ctx, constants::DEPTH32F_STENCIL8);
    let dst = make_fbo(&mut ctx, constants::DEPTH24_STENCIL8);
    let matching = make_fbo(&mut ctx, constants::DEPTH32F_STENCIL8);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, src);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst);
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
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION, "depth match");
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        0,
        0,
        4,
        4,
        constants::STENCIL_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "stencil match"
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
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "color only");
    // Negative control: matching depth/stencil formats blit cleanly.
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, matching);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        0,
        0,
        4,
        4,
        constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn clear_buffer_iv_and_draw_buffers_validation() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA32I,
        4,
        4,
    );
    ctx.clear_buffer_iv(constants::COLOR, 4, &[0; 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE, "draw buffer cap");
    ctx.clear_buffer_iv(constants::STENCIL, 1, &[0]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE, "stencil index");
    ctx.draw_buffers(&[constants::BACK]);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "BACK on an FBO"
    );
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0]);
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "attachment on default framebuffer"
    );
    ctx.draw_buffers(&[constants::BACK]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn blit_to_antialiased_default_framebuffer_rejects_multisampled_resolve() {
    for antialias in [true, false] {
        let mut ctx = context(GlApi::WebGl2);
        ctx.set_antialias(antialias);
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
        ctx.framebuffer_renderbuffer(
            constants::READ_FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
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
        let expected = if antialias {
            constants::INVALID_OPERATION
        } else {
            constants::NO_ERROR
        };
        assert_eq!(ctx.get_error(), expected, "antialias={antialias}");
    }
}

#[test]
fn webgl2_depth_texture_linear_filtering_is_incomplete() {
    let mut ctx = context(GlApi::WebGl2);
    let depth = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT32F,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::FLOAT,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        depth,
        0,
    );
    ctx.clear_depth(0.5);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
         uniform sampler2D u_tex;\nout vec4 fragColor;\n\
         void main(){fragColor=texture(u_tex,v_uv);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    let sample = |ctx: &mut GlContext, filter: u32| -> [u8; 4] {
        ctx.bind_texture(constants::TEXTURE_2D, depth);
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MIN_FILTER,
            filter as i32,
        );
        ctx.tex_parameteri(
            constants::TEXTURE_2D,
            constants::TEXTURE_MAG_FILTER,
            filter as i32,
        );
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let px = ctx.read_pixels(4, 4, 1, 1);
        [px[0], px[1], px[2], px[3]]
    };
    let nearest = sample(&mut ctx, constants::NEAREST);
    assert!(nearest[0] > 100, "NEAREST depth sample: {nearest:?}");
    let linear = sample(&mut ctx, constants::LINEAR);
    assert_eq!(linear, [0, 0, 0, 255], "LINEAR depth texture is incomplete");

    // Negative control: WebGL 1 WEBGL_depth_texture LINEAR remains filterable.
    let mut ctx1 = context(GlApi::WebGl1);
    ctx1.enable_extension("WEBGL_depth_texture");
    let depth1 = ctx1.create_texture();
    ctx1.bind_texture(constants::TEXTURE_2D, depth1);
    ctx1.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    let fbo1 = ctx1.create_framebuffer();
    ctx1.bind_framebuffer(constants::FRAMEBUFFER, fbo1);
    ctx1.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        depth1,
        0,
    );
    ctx1.clear_depth(0.5);
    ctx1.clear(constants::DEPTH_BUFFER_BIT);
    ctx1.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let prog1 = link(
        &mut ctx1,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
         void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform sampler2D u_tex;\nvarying vec2 v_uv;\n\
         void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
    );
    ctx1.use_program(prog1);
    ctx1.uniform1i(ctx1.get_uniform_location(prog1, "u_tex"), 0);
    covering_triangle(&mut ctx1);
    ctx1.viewport(0, 0, 8, 8);
    ctx1.bind_texture(constants::TEXTURE_2D, depth1);
    ctx1.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx1.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MAG_FILTER,
        constants::LINEAR as i32,
    );
    ctx1.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx1.clear(constants::COLOR_BUFFER_BIT);
    ctx1.draw_arrays(constants::TRIANGLES, 0, 3);
    let px = ctx1.read_pixels(4, 4, 1, 1);
    assert!(px[0] > 100, "WebGL 1 LINEAR depth sample: {px:?}");
}

#[test]
fn shared_depth_deferred_clear_materializes_before_hydration() {
    let mut ctx = context(GlApi::WebGl2);
    let depth = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT32F,
        4,
        4,
        constants::DEPTH_COMPONENT,
        constants::FLOAT,
        None,
    );
    let fbo_a = ctx.create_framebuffer();
    let fbo_b = ctx.create_framebuffer();
    for fbo in [fbo_a, fbo_b] {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            depth,
            0,
        );
    }
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    ctx.ensure_fbo_hydrated(fbo_a);
    assert!(close(
        ctx.framebuffers
            .get(&fbo_a)
            .unwrap()
            .target
            .depth
            .as_ref()
            .unwrap()[0],
        0.25
    ));

    let ds_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, ds_rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH24_STENCIL8, 4, 4);
    let stencil_a = ctx.create_framebuffer();
    let stencil_b = ctx.create_framebuffer();
    for fbo in [stencil_a, stencil_b] {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::RENDERBUFFER,
            ds_rb,
        );
    }
    ctx.bind_framebuffer(constants::FRAMEBUFFER, stencil_b);
    ctx.clear_stencil(7);
    ctx.clear(constants::STENCIL_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, stencil_a);
    ctx.ensure_fbo_hydrated(stencil_a);
    assert_eq!(
        ctx.framebuffers
            .get(&stencil_a)
            .unwrap()
            .target
            .stencil
            .as_ref()
            .unwrap()[0],
        7
    );
}

#[test]
fn balanced_quality_matches_exact_for_sampled_shared_float_target() {
    let render = |quality: GlQuality| -> Vec<u8> {
        let mut ctx = make_context(
            128,
            128,
            GlApi::WebGl2,
            true,
            true,
            DEFAULT_MAX_MEMORY_BYTES,
        );
        ctx.set_quality(quality);
        ctx.enable_extension("EXT_color_buffer_float");
        ctx.viewport(0, 0, 128, 128);
        let input = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, input);
        let mut data = Vec::new();
        for y in 0..64 {
            for x in 0..64 {
                let rgb = if x < 32 && y < 32 {
                    [255u8, 0, 0]
                } else if x >= 32 && y < 32 {
                    [0, 255, 0]
                } else if x < 32 && y >= 32 {
                    [0, 0, 255]
                } else {
                    [255, 255, 255]
                };
                data.extend_from_slice(&rgb);
            }
        }
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGB8,
            64,
            64,
            constants::RGB,
            constants::UNSIGNED_BYTE,
            Some(&data),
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
        let color = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            128,
            128,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        let fbo_a = ctx.create_framebuffer();
        let fbo_b = ctx.create_framebuffer();
        for fbo in [fbo_a, fbo_b] {
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            ctx.framebuffer_texture_2d(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                constants::TEXTURE_2D,
                color,
                0,
            );
        }
        let prog = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler2D u_tex;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_tex,v_uv);}",
        );
        ctx.use_program(prog);
        ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.bind_texture(constants::TEXTURE_2D, input);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
        ctx.bind_texture(constants::TEXTURE_2D, input);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.bind_texture(constants::TEXTURE_2D, color);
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
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.read_pixels(0, 0, 128, 128)
    };
    assert_eq!(
        render(GlQuality::balanced()),
        render(GlQuality::exact()),
        "sampled shared float renders must match exact sampling"
    );
}

#[test]
fn transform_feedback_preserves_large_uint_attribute_bytes() {
    let mut ctx = context(GlApi::WebGl2);
    let src_data = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let src = ctx.create_buffer();
    ctx.bind_buffer(constants::COPY_READ_BUFFER, src);
    ctx.buffer_data(constants::COPY_READ_BUFFER, &src_data);
    let bad = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, bad);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 8]);
    let out = ctx.create_buffer();
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, out);
    ctx.buffer_data(constants::COPY_WRITE_BUFFER, &[0u8; 8]);
    let vs_src = "#version 300 es\nin uint in_data;\nflat out uint out_data;\n\
                  void main() { out_data = in_data; }";
    let fs_src = "#version 300 es\nprecision mediump float;\nvoid main() {}";
    let prog = {
        let vs = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs, vs_src);
        assert!(ctx.compile_shader(vs));
        let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs, fs_src);
        assert!(ctx.compile_shader(fs));
        let prog = ctx.create_program();
        ctx.attach_shader(prog, vs);
        ctx.attach_shader(prog, fs);
        ctx.transform_feedback_varyings(
            prog,
            vec!["out_data".to_string()],
            constants::SEPARATE_ATTRIBS,
        );
        assert!(ctx.link_program(prog));
        prog
    };
    let tf = ctx.create_transform_feedback();
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, 0);
    ctx.use_program(prog);
    ctx.enable_vertex_attrib_array(0);
    ctx.bind_buffer(constants::ARRAY_BUFFER, src);
    ctx.vertex_attrib_i_pointer(0, 1, constants::UNSIGNED_INT, 0, 0);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.draw_buffers(&[constants::NONE]);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 2);
    ctx.end_transform_feedback();
    ctx.disable(constants::RASTERIZER_DISCARD);
    ctx.bind_buffer(constants::ARRAY_BUFFER, bad);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, 0);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::COPY_WRITE_BUFFER, out);
    let mut dest = [0u8; 8];
    ctx.get_buffer_sub_data(constants::COPY_WRITE_BUFFER, 0, &mut dest);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(dest, src_data);
}

#[test]
fn webgl1_depth_stencil_texture_preserves_format_after_fbo_clear_sync() {
    for quality in [GlQuality::exact(), GlQuality::balanced()] {
        let mut ctx = context(GlApi::WebGl1);
        ctx.set_quality(quality);
        ctx.enable_extension("WEBGL_depth_texture");
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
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
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_depth(0.5);
        ctx.clear(constants::DEPTH_BUFFER_BIT);
        ctx.sync_texture_attachments(fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::TEXTURE_2D,
            0,
            0,
        );
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_ne!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE,
            "DEPTH_STENCIL texture must stay combined after FBO sync"
        );
        ctx.clear(constants::DEPTH_BUFFER_BIT);
        assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
    }
}

#[test]
fn webgl2_shadow_depth_texture_allows_linear_filtering() {
    let mut ctx = context(GlApi::WebGl2);
    let depth = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT16,
        2,
        2,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
        None,
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        depth,
        0,
    );
    ctx.clear_depth(0.75);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision mediump float;\n\
         uniform mediump sampler2DShadow u_shadow;\nin vec2 v_uv;\nout vec4 o;\n\
         void main(){float s=texture(u_shadow,vec3(v_uv,0.25));o=vec4(s,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_shadow"), 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.bind_texture(constants::TEXTURE_2D, depth);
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
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_COMPARE_MODE,
        constants::COMPARE_REF_TO_TEXTURE as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_COMPARE_FUNC,
        constants::LESS as i32,
    );
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let px = ctx.read_pixels(4, 4, 1, 1);
    assert_eq!(
        px,
        [255, 0, 0, 255],
        "LINEAR shadow compare must be complete"
    );
}

#[test]
fn unused_uint_helpers_and_ubo_uniform_member_compile() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision mediump float;\n\
         uniform Block { layout(row_major) uniform highp mat3 m; };\n\
         mediump float compare_uint(highp uint a, highp uint b){return a==b?1.0:0.0;}\n\
         void inc_uint(inout highp uint x){x = x + 1u;}\n\
         out vec4 o;\n\
         void main(){uint u = 1u; inc_uint(u); o = vec4(0.0, u == 2u ? 1.0 : 0.0, m[0][0], 1.0);}",
    );
    let ubo = ctx.create_buffer();
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, ubo);
    let data = [0u8; 64];
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), [0, 255, 0, 255]);
}

#[test]
fn essl1_const_loop_struct_array_and_equal_mat2_and_inout_copy_chain() {
    let vs = "attribute vec2 a_pos; void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let mut ctx = context(GlApi::WebGl1);
    ctx.viewport(0, 0, 8, 8);
    covering_triangle(&mut ctx);

    // 1. Constant-bound loop unrolling over struct array in ESSL 1.00 fragment shader.
    let p1 = link(
        &mut ctx,
        vs,
        "precision mediump float;\n\
         struct Light { int unused; vec3 color; };\n\
         const int numLights = 1;\n\
         void main(){\n\
           Light lights[numLights];\n\
           lights[0].color = vec3(0.0, 0.5, 0.0);\n\
           vec3 r = vec3(0.0);\n\
           for(int i=0;i<numLights;i++){r += lights[i].color;}\n\
           gl_FragColor = vec4(r, 1.0);\n\
         }",
    );
    ctx.use_program(p1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let px = ctx.read_pixels(4, 4, 1, 1);
    assert!((px[1] as i32 - 128).abs() <= 1 && px[3] == 255, "{px:?}");

    // 2. ESSL 1.00 user overload equal(mat2, mat2) compiles while sin(float) is rejected.
    let p2 = link(
        &mut ctx,
        vs,
        "precision mediump float;\n\
         bool equal(mat2 a, mat2 b){\n\
           for(int i=0;i<2;i++) for(int j=0;j<2;j++)\n\
             if(abs(a[i][j]-b[i][j])>0.0001) return false;\n\
           return true;\n\
         }\n\
         void main(){\n\
           int i = 0; mat2 m = mat2(i++, vec4(i++));\n\
           gl_FragColor = equal(m, mat2(0,1,1,1)) ? vec4(0.0,1.0,0.0,1.0) : vec4(1.0,0.0,0.0,1.0);\n\
         }",
    );
    ctx.use_program(p2);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), [0, 255, 0, 255]);
    let bad = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(
        bad,
        "float sin(float x){return x;} void main(){gl_FragColor=vec4(sin(1.0));}",
    );
    assert!(
        !ctx.compile_shader(bad),
        "sin(float) redecl must stay rejected"
    );

    // 3. In-param passed to inout with same-named global preserves coalesced copy chain.
    let p3 = link(
        &mut ctx,
        vs,
        "precision mediump float;\nuniform vec3 u_zero;\nvec3 p;\n\
         void G(inout vec3 q){p += q;}\n\
         void F(in vec3 p){G(p);}\n\
         void main(){F(u_zero + vec3(0.0, 1.0, 0.0)); gl_FragColor = vec4(p, 1.0);}",
    );
    ctx.use_program(p3);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), [0, 255, 0, 255]);
}

#[test]
fn bind_attrib_location_rejects_aliasing_inactive_attributes() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(
        vs,
        "#version 300 es\nin vec4 a_1;\nin vec4 a_2;\nvoid main(){gl_Position=vec4(0.0);}",
    );
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(
        fs,
        "#version 300 es\nprecision mediump float;\nout vec4 o;\nvoid main(){o=vec4(1.0);}",
    );
    assert!(ctx.compile_shader(fs));

    let aliased = ctx.create_program();
    ctx.attach_shader(aliased, vs);
    ctx.attach_shader(aliased, fs);
    ctx.bind_attrib_location(aliased, 2, "a_1");
    ctx.bind_attrib_location(aliased, 2, "a_2");
    assert!(
        !ctx.link_program(aliased),
        "aliasing two inactive attributes must fail link"
    );

    // Negative control: distinct locations on inactive attributes still link.
    let distinct = ctx.create_program();
    ctx.attach_shader(distinct, vs);
    ctx.attach_shader(distinct, fs);
    ctx.bind_attrib_location(distinct, 2, "a_1");
    ctx.bind_attrib_location(distinct, 3, "a_2");
    assert!(ctx.link_program(distinct));
}

#[test]
fn unrolled_loop_with_break_and_continue_indexes_sampler_array() {
    let vs = "attribute vec2 a_pos; void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let mut ctx = context(GlApi::WebGl1);
    ctx.viewport(0, 0, 8, 8);
    covering_triangle(&mut ctx);

    // 1. Sampler array indexed by loop var with a conditional break (not taken).
    let prog = link(
        &mut ctx,
        vs,
        "precision mediump float;\n\
         uniform sampler2D uni[2];\n\
         float zero(int x){return float(x)-float(x);}\n\
         void main(){\n\
           vec4 c = vec4(0.0);\n\
           for(int ii = 1; ii < 3; ++ii){\n\
             if(c.x > 255.0){ c.x = 255.0 + zero(ii); break; }\n\
             c += texture2D(uni[ii - 1], vec2(0.5, 0.5));\n\
           }\n\
           gl_FragColor = c;\n\
         }",
    );
    ctx.use_program(prog);
    for ii in 0..2u32 {
        ctx.active_texture(constants::TEXTURE0 + ii);
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        let px = [32u8, 16, 8, (ii * 9) as u8];
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&px),
        );
        let loc = ctx.get_uniform_location(prog, &format!("uni[{ii}]"));
        ctx.uniform1i(loc, ii as i32);
    }
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), [64, 32, 16, 9]);

    // 2. Taken break and continue in unrolled loops stop/skip the right iterations.
    let prog_bc = link(
        &mut ctx,
        vs,
        "precision mediump float;\n\
         uniform float u_stop;\n\
         void main(){\n\
           float vals[4];\n\
           vals[0] = 0.25; vals[1] = 0.5; vals[2] = 0.25; vals[3] = 0.5;\n\
           float acc = 0.0;\n\
           for(int i = 0; i < 4; ++i){\n\
             if(i == 1) continue;\n\
             if(float(i) >= u_stop) break;\n\
             acc += vals[i];\n\
           }\n\
           gl_FragColor = vec4(acc, 0.0, 0.0, 1.0);\n\
         }",
    );
    ctx.use_program(prog_bc);
    ctx.uniform1f(ctx.get_uniform_location(prog_bc, "u_stop"), 3.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let px = ctx.read_pixels(4, 4, 1, 1);
    // Trips i=0 (+0.25), i=1 (continue), i=2 (+0.25), i=3 (break) => 0.5 -> ~128.
    assert!((px[0] as i32 - 128).abs() <= 1 && px[3] == 255, "{px:?}");

    // 3. Folding an outer constant branch must not unmask a nested divergent MaskedMov.
    let prog_nested = link(
        &mut ctx,
        vs,
        "precision mediump float;\n\
         void main(){\n\
           float r = 0.0;\n\
           if (true) {\n\
             if (gl_FragCoord.x > 4.0) {\n\
               r = 1.0;\n\
             }\n\
           }\n\
           gl_FragColor = vec4(r, 0.0, 0.0, 1.0);\n\
         }",
    );
    ctx.use_program(prog_nested);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.read_pixels(1, 4, 1, 1)[0], 0, "left pixel stays 0");
    assert_eq!(
        ctx.read_pixels(6, 4, 1, 1)[0],
        255,
        "right pixel becomes 255"
    );
}
