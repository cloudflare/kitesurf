// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Framebuffer, renderbuffer, state, and texture lifecycle tests.

use super::*;

#[test]
fn oversized_shader_source_is_rejected() {
    let mut ctx = context(GlApi::WebGl1);
    let shader = ctx.create_shader(constants::VERTEX_SHADER);
    let huge = "a".repeat(MAX_SHADER_SOURCE_BYTES + 1);
    ctx.shader_source(shader, &huge);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn live_object_cap_rejects_new_objects() {
    let mut ctx = context(GlApi::WebGl1);
    let start = ctx.live_object_count();
    for _ in start..MAX_LIVE_OBJECTS {
        assert_ne!(ctx.create_buffer(), 0);
    }
    assert_eq!(ctx.create_buffer(), 0);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
}

/// Links a solid-color program and returns its id.
pub(super) fn solid_program(ctx: &mut GlContext, r: f32, g: f32, b: f32, a: f32) -> u32 {
    link(
        ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        &format!("precision mediump float;\nvoid main(){{gl_FragColor=vec4({r},{g},{b},{a});}}"),
    )
}

#[test]
fn webgl1_npot_render_target_is_complete_and_draws() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 3, 3);

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        3,
        3,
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
    // WebGL 1 NPOT render targets must be complete even with Repeat/Linear sampling.
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
}

#[test]
fn r2_render_to_texture_orientation() {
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
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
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

    // Draw red to the bottom half of the FBO (clip-space y in [-1, 0]).
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut vertices = Vec::new();
    for value in [
        -1.0f32, -1.0, 1.0, -1.0, -1.0, 0.0, -1.0, 0.0, 1.0, -1.0, 1.0, 0.0,
    ] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.viewport(0, 0, 4, 4);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // The GL bottom row reads back red.
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    // The texture stores that bottom row at level row 0.
    let mut bytes = vec![0u8; 4 * 4 * 4];
    assert!(ctx
        .textures
        .get(&tex)
        .expect("texture")
        .copy_level_rgba8(0, 0, &mut bytes));
    assert_eq!(
        &bytes[0..4],
        &[255, 0, 0, 255],
        "level row 0 is not the GL bottom row"
    );

    // A second pass samples the texture: v=0.25 is red, v=0.75 is the clear color.
    let sample = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform sampler2D u_tex;\nuniform float u_v;\n\
             void main(){gl_FragColor=texture2D(u_tex,vec2(0.5,u_v));}",
    );
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.viewport(0, 0, 8, 8);
    ctx.use_program(sample);
    covering_triangle(&mut ctx);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.uniform1i(ctx.get_uniform_location(sample, "u_tex"), 0);
    let v = ctx.get_uniform_location(sample, "u_v");
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform1f(v, 0.25);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [255, 0, 0, 255],
        "v=0.25 must sample red"
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform1f(v, 0.75);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 0, 0, 255],
        "v=0.75 must sample the clear color"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn sampler_object_completeness_uses_bound_sampler_state() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nuniform sampler2D u_tex;\n\
             in vec2 v_uv;\nout vec4 fragColor;\nvoid main(){fragColor=texture(u_tex,v_uv);}",
    );
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let red = [255u8, 0, 0, 255].repeat(4);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&red),
    );
    // The texture's own sampler is complete without mips.
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    let location = ctx.get_uniform_location(prog, "u_tex");
    ctx.uniform1i(location, 0);

    // A bound sampler object requiring mips makes the texture incomplete.
    let sampler = ctx.create_sampler();
    ctx.sampler_parameteri(
        sampler,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    ctx.bind_sampler(0, sampler);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 0, 0, 255],
        "sampler object was ignored"
    );

    // Negative control: unbinding the sampler object falls back to the texture's filter.
    ctx.bind_sampler(0, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn alpha_false_draw_forces_opaque_without_a_per_draw_scan() {
    let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 0.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let pixel = ctx.read_pixels(2, 2, 1, 1);
    assert_eq!(
        pixel,
        vec![255, 0, 0, 255],
        "alpha:false draw left a translucent alpha"
    );
}

#[test]
fn alpha_false_blit_forces_opaque_only_over_the_destination_rect() {
    let mut ctx = make_context(4, 4, GlApi::WebGl2, false, false, DEFAULT_MAX_MEMORY_BYTES);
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
    ctx.clear_color(1.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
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
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    assert_eq!(ctx.read_pixels(3, 3, 1, 1), vec![0, 0, 0, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn end_frame_clears_only_without_preserve_drawing_buffer() {
    let config = |preserve| ContextConfig {
        width: 4,
        height: 4,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: preserve,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    };
    let mut discard = GlContext::new(config(false)).expect("context");
    discard.clear_color(1.0, 0.0, 0.0, 1.0);
    discard.clear(constants::COLOR_BUFFER_BIT);
    discard.end_frame();
    assert!(discard.framebuffer_rgba8().iter().all(|b| *b == 0));
    discard.default_target.materialize_all();
    assert!(discard
        .default_target
        .depth
        .as_ref()
        .expect("depth")
        .iter()
        .all(|d| *d == 1.0));

    let mut keep = GlContext::new(config(true)).expect("context");
    keep.clear_color(1.0, 0.0, 0.0, 1.0);
    keep.clear(constants::COLOR_BUFFER_BIT);
    keep.end_frame();
    assert_eq!(&keep.framebuffer_rgba8()[0..4], &[255, 0, 0, 255]);
}

#[test]
fn tex_image_2d_on_level_one_preserves_pending_fbo_draw() {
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
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        2,
        2,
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
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);

    // Redefining level 1 must flush the pending level-0 draw, not discard it.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
}

#[test]
fn generate_mipmap_uses_fresh_level_zero_from_pending_fbo_draw() {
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
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);

    // The FBO is still bound: generateMipmap must flush the draw into level 0 first.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut mip1 = vec![0u8; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&tex)
        .expect("texture")
        .copy_level_rgba8(0, 1, &mut mip1));
    assert_eq!(&mip1[0..4], &[255, 0, 0, 255], "mip 1 used a stale level 0");
}

#[test]
fn copy_tex_sub_image_2d_into_attached_texture_survives_next_sync() {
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

    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A scissored clear that excludes the copied texel marks the FBO dirty.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.enable(constants::SCISSOR_TEST);
    ctx.scissor(1, 1, 3, 3);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.disable(constants::SCISSOR_TEST);
    // Binding away leaves the shadow dirty until a sync or sample uploads it.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let mut bytes = vec![0u8; 4 * 4 * 4];
    assert!(ctx
        .textures
        .get(&tex)
        .expect("texture")
        .copy_level_rgba8(0, 0, &mut bytes));
    assert_eq!(
        &bytes[0..4],
        &[255, 0, 0, 255],
        "sync reverted the copied texel"
    );
    // The scissored clear covered GL y 1..4 and x 1..4, i.e. level row 1, column 1.
    assert_eq!(&bytes[20..24], &[0, 0, 0, 255]);
}

#[test]
fn webgl1_npot_generate_mipmap_is_invalid_operation() {
    let mut ctx = context(GlApi::WebGl1);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        3,
        3,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0u8; 3 * 3 * 4]),
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    // Negative control: a power-of-two texture still generates mips.
    let pot = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, pot);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn memory_counter_matches_the_object_graph_and_charges_programs() {
    let mut ctx = context(GlApi::WebGl1);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    let before = ctx.memory_used_bytes();
    for _ in 0..1000 {
        let buffer = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
        ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 64]);
    }
    assert_eq!(
        ctx.memory_used_bytes() - before,
        1000 * (size_of::<BufferObject>() + 64)
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    let _prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    assert!(ctx.memory_used_bytes() > before + 1000 * 64);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

/// Inactive FBO shadows stay capped and are evicted to make room for an allocation: binding
/// keeps at most 32 MiB, and a request that cannot fit drops the rest after syncing.
#[test]
fn inactive_fbo_targets_are_evicted_before_an_allocation_fails() {
    const MIB: usize = 1024 * 1024;
    // Nine 512x512 RGBA32F render targets: 4 MiB of texture plus a 4 MiB shadow each.
    // Binding away keeps at most 32 MiB of inactive shadows.
    let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 55 * MIB);
    ctx.enable_extension("EXT_color_buffer_float");
    let colors = [
        [1.0f32, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    let mut fbos = Vec::new();
    for color in colors {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA32F, 512, 512);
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
        ctx.viewport(0, 0, 512, 512);
        let prog = solid_program(&mut ctx, color[0], color[1], color[2], 1.0);
        ctx.use_program(prog);
        covering_triangle(&mut ctx);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        fbos.push(fbo);
    }
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let retained: usize = ctx
        .framebuffers
        .values()
        .map(|fbo| fbo.target.byte_size())
        .sum();
    let evicted = ctx
        .framebuffers
        .values()
        .filter(|fbo| fbo.target_evicted)
        .count();
    assert_eq!(evicted, 1, "the 32 MiB inactive cap must drop one shadow");
    assert_eq!(retained, 8 * 4 * MIB, "eight 4 MiB shadows stay retained");
    assert_eq!(ctx.fbo_target_evictions, 1);
    // A single-level 2048x2048 RGBA8 texture needs 16 MiB; with the retained shadows it
    // cannot fit the 60 MiB budget until eviction frees them.
    const PROBE_BYTES: usize = 2048 * 2048 * 4;
    let used = ctx.memory_used_bytes();
    assert!(used + PROBE_BYTES > ctx.max_memory_bytes, "used {used}");

    let probe = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, probe);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 2048, 2048);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "eviction must free the allocation"
    );
    assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    let evicted = ctx
        .framebuffers
        .values()
        .filter(|fbo| fbo.target_evicted)
        .count();
    assert_eq!(evicted, 9, "every inactive target must be dropped");
    assert_eq!(ctx.fbo_target_evictions, 9);
    assert!(ctx
        .framebuffers
        .values()
        .all(|fbo| fbo.target.byte_size() == 0));

    // Freeing the probe leaves room to rebuild each target from its attachment.
    ctx.delete_texture(probe);
    for (fbo, color) in fbos.iter().zip(colors) {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, *fbo);
        let want = [
            color[0] as u8 * 255,
            color[1] as u8 * 255,
            color[2] as u8 * 255,
            255,
        ];
        assert_eq!(ctx.read_pixels(0, 0, 1, 1), want.to_vec(), "fbo {fbo}");
        assert_eq!(ctx.read_pixels(511, 511, 1, 1), want.to_vec(), "fbo {fbo}");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert!(!ctx.framebuffers.get(fbo).expect("fbo").target_evicted);
    }
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn create_refuses_objects_past_the_memory_budget() {
    let roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let target_bytes = roomy.memory_used_bytes();
    drop(roomy);
    // Room for two empty programs and eight spare bytes, but not a third program.
    let budget = target_bytes + 2 * program_object_bytes() + 8;
    let mut ctx = make_context(1, 1, GlApi::WebGl1, false, false, budget);
    let first = ctx.create_program();
    let second = ctx.create_program();
    assert_ne!(first, 0);
    assert_ne!(second, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let used = ctx.memory_used_bytes();
    assert_eq!(used, target_bytes + 2 * program_object_bytes());

    // Empty programs must not creep past a cap this small one allocation at a time.
    assert_eq!(ctx.create_program(), 0);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(
        ctx.memory_used_bytes(),
        used,
        "a refused create drifted the counter"
    );
    assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);

    // The same guard covers every registry, not just programs.
    assert_eq!(ctx.create_vertex_array(), 0);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.create_texture(), 0);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.memory_used_bytes(), used);

    // Freeing a program makes room again: the cap is a live budget, not a latch.
    ctx.delete_program(first);
    let third = ctx.create_program();
    assert_ne!(third, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.memory_used_bytes(), used);
    assert!(ctx.memory_used_bytes() <= ctx.max_memory_bytes);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // A default 32 MiB cap binds before the live-object limit, so empty programs cannot
    // creep past it one allocation at a time.
    let mut roomy = context(GlApi::WebGl1);
    let mut created = 0usize;
    while roomy.create_program() != 0 {
        created += 1;
        assert!(
            roomy.memory_used_bytes() <= roomy.max_memory_bytes,
            "passed the cap"
        );
    }
    assert_eq!(roomy.get_error(), constants::OUT_OF_MEMORY);
    assert!(
        created < MAX_LIVE_OBJECTS,
        "created {created} empty programs inside the cap"
    );
    assert_eq!(roomy.memory_used_bytes(), scan_memory(&roomy));
}

#[test]
fn bind_attrib_location_enforces_the_name_limit_and_the_budget() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = ctx.create_program();
    let oversized = "a".repeat(MAX_PROGRAM_IDENTIFIER_BYTES + 1);
    let before = ctx.memory_used_bytes();
    ctx.bind_attrib_location(prog, 0, &oversized);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert!(ctx
        .programs
        .get(&prog)
        .expect("program")
        .bound_attribs
        .is_empty());
    assert_eq!(
        ctx.memory_used_bytes(),
        before,
        "a rejected name was charged"
    );

    // The longest legal identifier still has to fit the remaining budget.
    let roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let target_bytes = roomy.memory_used_bytes();
    drop(roomy);
    let budget = target_bytes + program_object_bytes() + 16;
    let mut tight = make_context(1, 1, GlApi::WebGl1, false, false, budget);
    let prog = tight.create_program();
    assert_ne!(prog, 0);
    let used = tight.memory_used_bytes();
    let longest = "a".repeat(MAX_PROGRAM_IDENTIFIER_BYTES);
    tight.bind_attrib_location(prog, 0, &longest);
    assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
    assert!(tight
        .programs
        .get(&prog)
        .expect("program")
        .bound_attribs
        .is_empty());
    assert_eq!(
        tight.memory_used_bytes(),
        used,
        "a refused bind drifted the counter"
    );

    // Negative control: a short name inside the headroom binds and stays inside the cap.
    tight.bind_attrib_location(prog, 0, "a_pos");
    assert_eq!(tight.get_error(), constants::NO_ERROR);
    assert_eq!(
        tight
            .programs
            .get(&prog)
            .expect("program")
            .bound_attribs
            .len(),
        1
    );
    assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
    assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));
}

#[test]
fn linking_past_memory_budget_fails_with_out_of_memory() {
    // Linking consumes the shaders' raw IR, so a program only has to be refused when its
    // own tables cost more than the IR they release. A wide uniform block makes that true.
    let src = many_uniform_source(512);
    let vs_src = "precision highp float;\nattribute vec2 a_pos;\n\
                      void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let mut roomy = make_context(1, 1, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let vs = roomy.create_shader(constants::VERTEX_SHADER);
    roomy.shader_source(vs, vs_src);
    assert!(roomy.compile_shader(vs));
    let fs = roomy.create_shader(constants::FRAGMENT_SHADER);
    roomy.shader_source(fs, &src);
    assert!(roomy.compile_shader(fs));
    let used = roomy.memory_used_bytes();
    let prog = roomy.create_program();
    roomy.attach_shader(prog, vs);
    roomy.attach_shader(prog, fs);
    assert!(roomy.link_program(prog));
    let linked = roomy.memory_used_bytes();
    assert!(linked > used, "the linked program retained nothing");
    // The link releases the raw IR, so only the program's own tables can pass the cap.
    let cap = linked - 1;

    // A budget one byte short of that total refuses the link and keeps the cap.
    let mut tight = make_context(1, 1, GlApi::WebGl1, false, false, cap);
    let vs = tight.create_shader(constants::VERTEX_SHADER);
    tight.shader_source(vs, vs_src);
    assert!(tight.compile_shader(vs));
    let fs = tight.create_shader(constants::FRAGMENT_SHADER);
    tight.shader_source(fs, &src);
    assert!(tight.compile_shader(fs));
    assert_eq!(
        tight.memory_used_bytes(),
        used,
        "the tight context compiled differently"
    );
    let prog = tight.create_program();
    tight.attach_shader(prog, vs);
    tight.attach_shader(prog, fs);
    assert!(!tight.link_program(prog));
    assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
    assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
    assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));

    // Negative control: one byte of headroom links and stays inside the cap.
    let mut fits = make_context(1, 1, GlApi::WebGl1, false, false, cap + 1);
    let vs = fits.create_shader(constants::VERTEX_SHADER);
    fits.shader_source(vs, vs_src);
    assert!(fits.compile_shader(vs));
    let fs = fits.create_shader(constants::FRAGMENT_SHADER);
    fits.shader_source(fs, &src);
    assert!(fits.compile_shader(fs));
    let prog = fits.create_program();
    fits.attach_shader(prog, vs);
    fits.attach_shader(prog, fs);
    assert!(
        fits.link_program(prog),
        "log {:?}",
        fits.get_program_info_log(prog)
    );
    assert_eq!(fits.get_error(), constants::NO_ERROR);
    assert_eq!(fits.memory_used_bytes(), linked);
    assert!(fits.memory_used_bytes() <= fits.max_memory_bytes);
}

#[test]
fn delete_releases_every_tracked_object() {
    let mut ctx = context(GlApi::WebGl1);
    let baseline = ctx.memory_used_bytes();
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
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 4, 4);
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(
        vs,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
    );
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(
        fs,
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}",
    );
    assert!(ctx.compile_shader(fs));
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    assert!(ctx.link_program(prog));
    let vao = ctx.create_vertex_array();
    let sampler = ctx.create_sampler();
    assert!(ctx.memory_used_bytes() > baseline);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    ctx.delete_framebuffer(fbo);
    ctx.delete_renderbuffer(rb);
    ctx.delete_program(prog);
    ctx.delete_shader(vs);
    ctx.delete_shader(fs);
    ctx.delete_vertex_array(vao);
    ctx.delete_sampler(sampler);
    ctx.delete_texture(tex);
    assert_eq!(ctx.memory_used_bytes(), baseline);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn deferred_delete_shader_still_links_and_reclaims_on_program_delete() {
    let mut ctx = context(GlApi::WebGl1);
    let baseline = ctx.memory_used_bytes();
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, VS);
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, FS);
    assert!(ctx.compile_shader(fs));
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    // WebGL flags an attached shader for deletion instead of dropping it under the program.
    ctx.delete_shader(vs);
    ctx.delete_shader(fs);
    assert_eq!(
        ctx.shaders.len(),
        2,
        "a deleted attached shader must survive"
    );
    assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
    assert_eq!(ctx.shaders.len(), 2, "the link dropped a flagged shader");
    // Deleting the last referencing program reaps both flagged shaders.
    ctx.delete_program(prog);
    assert!(ctx.shaders.is_empty(), "flagged shaders leaked");
    assert_eq!(
        ctx.memory_used_bytes(),
        baseline,
        "flagged shaders leaked bytes"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // Negative control: a shader that was never deleted outlives the program.
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, VS);
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, FS);
    assert!(ctx.compile_shader(fs));
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    assert!(ctx.link_program(prog));
    ctx.delete_program(prog);
    assert_eq!(
        ctx.shaders.len(),
        2,
        "an undeleted shader must outlive its program"
    );
    ctx.delete_shader(vs);
    ctx.delete_shader(fs);
    assert_eq!(ctx.memory_used_bytes(), baseline);
}

#[test]
fn deleted_current_program_keeps_drawing_and_reclaims_on_unbind() {
    let mut ctx = context(GlApi::WebGl1);
    covering_triangle(&mut ctx);
    let baseline = ctx.memory_used_bytes();
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform vec4 u_tint;\n\
             void main(){gl_FragColor=u_tint;}",
    );
    ctx.use_program(prog);
    let attached = ctx.programs.get(&prog).expect("program").attached.clone();
    for shader in attached {
        ctx.delete_shader(shader);
    }
    // WebGL keeps a deleted program installed while it is the current one.
    ctx.delete_program(prog);
    assert!(
        ctx.programs.contains_key(&prog),
        "the current program was reaped early"
    );
    assert_eq!(
        ctx.get_parameter(constants::CURRENT_PROGRAM),
        ParameterValue::Int(prog as i32)
    );

    // Draws, uniforms and state queries still work through the deleted program.
    let tint = ctx.get_uniform_location(prog, "u_tint");
    assert!(tint >= 0, "the deleted program lost its uniform locations");
    ctx.uniform4f(tint, 0.0, 1.0, 0.0, 1.0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 255, 0, 255],
        "the deleted program stopped drawing"
    );

    // Binding it again is allowed; only a bind to a deleted non-current program is an error.
    ctx.use_program(prog);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Unbinding reaps the program and both shaders that were deleted under it.
    ctx.use_program(0);
    assert!(
        !ctx.programs.contains_key(&prog),
        "the deferred program leaked"
    );
    assert!(ctx.shaders.is_empty(), "the deleted shaders leaked");
    assert_eq!(
        ctx.memory_used_bytes(),
        baseline,
        "deferred delete leaked bytes"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // A deleted program that is not current is reaped immediately.
    let other = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}",
    );
    let shaders = ctx.programs.get(&other).expect("program").attached.clone();
    ctx.delete_program(other);
    assert!(
        !ctx.programs.contains_key(&other),
        "a non-current program survived its delete"
    );
    ctx.use_program(other);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    for shader in shaders {
        ctx.delete_shader(shader);
    }
    assert_eq!(
        ctx.memory_used_bytes(),
        baseline,
        "the immediate delete leaked bytes"
    );
}

#[test]
fn relink_after_raw_dropped_recompiles_from_packed_source() {
    let mut ctx = context(GlApi::WebGl1);
    let vs_src = "precision highp float;\nattribute vec2 a_pos;\n\
                      void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let fs_src = "precision mediump float;\n\
                      void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, vs_src);
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, fs_src);
    assert!(ctx.compile_shader(fs));
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
    // The first link consumed the raw IR instead of cloning it.
    assert!(
        ctx.shaders.get(&vs).expect("vs").raw.is_none(),
        "link cloned the vertex IR"
    );
    assert!(
        ctx.shaders.get(&fs).expect("fs").raw.is_none(),
        "link cloned the fragment IR"
    );
    let after_first_link = ctx.memory_used_bytes();
    assert!(after_first_link > 0);

    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    let after_first_draw = ctx.memory_used_bytes();

    // A second link re-parses the packed source and keeps the same memory footprint.
    assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
    assert!(
        ctx.shaders.get(&vs).expect("vs").raw.is_none(),
        "relink retained vertex IR"
    );
    assert_eq!(
        ctx.memory_used_bytes(),
        after_first_draw,
        "relink changed the footprint"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    ctx.use_program(prog);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [255, 0, 0, 255],
        "relink changed the render"
    );
}

#[test]
fn get_shader_source_roundtrips_packed_source() {
    let mut ctx = context(GlApi::WebGl1);
    let baseline = ctx.memory_used_bytes();
    let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
    let source = realistic_fragment(0);
    assert!(
        source.len() > 2048,
        "test source is only {} B",
        source.len()
    );
    ctx.shader_source(shader, &source);
    assert_eq!(
        ctx.get_shader_source(shader).as_deref(),
        Some(source.as_str())
    );
    let packed = ctx
        .shaders
        .get(&shader)
        .expect("shader")
        .source
        .heap_bytes();
    assert!(
        packed * 2 < source.len(),
        "{packed} B retained for {} B",
        source.len()
    );
    assert!(ctx.memory_used_bytes() - baseline <= packed + size_of::<ShaderObject>());
    // The source survives a compile, which only reads the packed form.
    assert!(ctx.compile_shader(shader));
    assert_eq!(
        ctx.get_shader_source(shader).as_deref(),
        Some(source.as_str())
    );
    assert_eq!(
        ctx.get_shader_source(0),
        None,
        "unknown shader returned a source"
    );
}

/// A Three.js-shaped fragment shader: long, indented, and highly repetitive.
pub(super) fn realistic_fragment(layer: usize) -> String {
    let mut src = String::from(
        "precision highp float;\nprecision highp int;\n\
             varying vec2 v_uv;\n\
             uniform sampler2D u_diffuse;\nuniform sampler2D u_normal_map;\n\
             uniform vec4 u_tint;\nuniform vec3 u_light_direction;\n\
             uniform vec3 u_light_color;\nuniform float u_roughness;\n\
             uniform float u_metallic;\nuniform mat4 u_shadow_matrix;\n",
    );
    for index in 0..8 {
        src.push_str(&format!("uniform vec4 u_layer_{index};\n"));
    }
    for index in 0..5 {
        src.push_str(&format!(
            "vec3 layer_{index}(vec2 uv) {{\n\
                 \x20   vec4 texel = texture2D(u_diffuse, uv + vec2({index}.0) * 0.001);\n\
                 \x20   vec3 normal = texture2D(u_normal_map, uv).xyz * 2.0 - 1.0;\n\
                 \x20   float ndotl = max(dot(normalize(normal), u_light_direction), 0.0);\n\
                 \x20   vec3 half_vec = normalize(u_light_direction + vec3(0.0, 0.0, 1.0));\n\
                 \x20   float spec = pow(max(dot(normalize(normal), half_vec), 0.0), 32.0);\n\
                 \x20   return texel.rgb * ndotl * u_light_color + spec * u_roughness;\n\
                 }}\n"
        ));
    }
    src.push_str("void main() {\n    vec2 uv = v_uv;\n    vec3 color = vec3(0.0);\n");
    for index in 0..5 {
        src.push_str(&format!(
            "    color += layer_{index}(uv) * u_layer_{index}.rgb;\n"
        ));
    }
    src.push_str(&format!(
        "    color *= u_tint.rgb * {layer}.0;\n    gl_FragColor = vec4(color, 1.0);\n}}\n"
    ));
    src
}

#[test]
fn shader_memory_compaction_budget() {
    let mut ctx = context(GlApi::WebGl1);
    let baseline = ctx.memory_used_bytes();
    let mut programs = Vec::new();
    let mut source_bytes = 0usize;
    for layer in 0..20 {
        let source = realistic_fragment(layer);
        source_bytes += source.len();
        programs.push(link(&mut ctx, VS, &source));
    }
    let linked = ctx.memory_used_bytes() - baseline;
    let per_program = linked / programs.len();
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    assert!(
        per_program < 8192,
        "{per_program} B retained per linked program from {} B of GLSL",
        source_bytes / programs.len()
    );

    // Flagging every shader for deletion keeps its bytes while a program still attaches it.
    let mut shaders = Vec::new();
    for &prog in &programs {
        let attached = ctx.programs.get(&prog).expect("program").attached.clone();
        for shader in attached {
            ctx.delete_shader(shader);
            shaders.push(shader);
        }
    }
    assert_eq!(
        ctx.shaders.len(),
        shaders.len(),
        "flagged shaders were reaped early"
    );
    assert_eq!(
        ctx.memory_used_bytes() - baseline,
        linked,
        "flagging changed the footprint"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // Deleting the programs reaps every flagged shader and returns to the baseline.
    for prog in programs {
        ctx.delete_program(prog);
    }
    assert!(ctx.shaders.is_empty(), "flagged shaders leaked");
    assert_eq!(ctx.memory_used_bytes(), baseline, "cleanup leaked bytes");
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn shader_and_program_objects_stay_compact() {
    // wasm32: 44 B for a shader and a single-pointer hash bucket for a boxed program.
    let shader_budget = if size_of::<usize>() == 4 { 48 } else { 80 };
    assert!(
        size_of::<ShaderObject>() <= shader_budget,
        "ShaderObject grew to {} B",
        size_of::<ShaderObject>()
    );
    assert!(
        size_of::<(u32, Box<ProgramObject>)>() <= 2 * size_of::<usize>(),
        "a program hash bucket grew to {} B",
        size_of::<(u32, Box<ProgramObject>)>()
    );
    assert!(size_of::<ProgramObject>() > size_of::<(u32, Box<ProgramObject>)>());
}

#[test]
fn clear_bufferfv_keeps_an_alpha_false_drawing_buffer_opaque() {
    let mut ctx = make_context(4, 4, GlApi::WebGl2, false, false, DEFAULT_MAX_MEMORY_BYTES);
    // The WebGL 2 shape: `drawbuffer` is a draw-buffer slot, not an attachment enum.
    ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 0.25]);
    assert_eq!(
        ctx.framebuffer_rgba8()[3],
        255,
        "zero-copy plane kept the requested alpha"
    );
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

    // Negative controls: `alpha: true` keeps 0.25, and an FBO keeps it in both modes.
    let mut alpha = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
    alpha.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 0.25]);
    assert_eq!(alpha.framebuffer_rgba8()[3], 64);
    assert_eq!(alpha.read_pixels(0, 0, 1, 1)[3], 64);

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
    ctx.clear_bufferfv(constants::COLOR, 0, &[0.0, 1.0, 0.0, 0.25]);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 64]);
}

#[test]
fn resize_keeps_an_alpha_false_drawing_buffer_opaque() {
    let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.framebuffer_rgba8()[3], 255);
    ctx.resize(8, 8).expect("resize");
    let plane = ctx.framebuffer_rgba8();
    assert_eq!(plane.len(), 8 * 8 * 4);
    assert!(
        plane.iter().skip(3).step_by(4).all(|a| *a == 255),
        "the reallocated plane is transparent until the next clear"
    );
    assert_eq!(ctx.read_pixels(7, 7, 1, 1)[3], 255);

    // Negative control: `alpha: true` keeps the freshly zeroed plane transparent.
    let mut alpha = make_context(4, 4, GlApi::WebGl1, false, true, DEFAULT_MAX_MEMORY_BYTES);
    alpha.clear_color(0.0, 0.0, 0.0, 1.0);
    alpha.clear(constants::COLOR_BUFFER_BIT);
    alpha.resize(8, 8).expect("resize");
    assert_eq!(alpha.framebuffer_rgba8()[3], 0);
    assert_eq!(alpha.read_pixels(7, 7, 1, 1)[3], 0);
}

#[test]
fn renderbuffer_restorage_resizes_the_attached_framebuffer() {
    let mut ctx = context(GlApi::WebGl1);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 4, 4);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    // Re-specify the storage while it is attached: the FBO must follow the new size.
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 8, 8);
    assert_eq!(ctx.framebuffers.get(&fbo).expect("fbo").target.width, 8);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(&ctx.read_pixels(0, 0, 4, 4)[0..4], &[0, 255, 0, 255]);
    assert_eq!(
        &ctx.read_pixels(4, 4, 1, 1)[0..4],
        &[0, 255, 0, 255],
        "grown region"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // A depth-only FBO follows its renderbuffer too.
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
    let depth_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, depth_fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 8, 8);
    let target = &ctx.framebuffers.get(&depth_fbo).expect("fbo").target;
    assert_eq!((target.width, target.height), (8, 8));
    assert_eq!(target.depth.as_ref().expect("depth").len(), 8 * 8);

    // Negative control: re-storing an unattached renderbuffer leaves this FBO alone.
    let spare = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, spare);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 16, 16);
    assert_eq!(ctx.framebuffers.get(&fbo).expect("fbo").target.width, 8);
    assert_eq!(
        ctx.framebuffers.get(&depth_fbo).expect("fbo").target.width,
        8
    );
}

#[test]
fn renderbuffer_restorage_keeps_unsynced_color_texture_draws() {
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
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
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
    ctx.viewport(0, 0, 4, 4);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    // The red clear lives in the plane only; re-specifying the depth renderbuffer must
    // flush it to the colour texture before the FBO is rebuilt from its attachments.
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (width, height, pixels) = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("colour texture");
    assert_eq!((width, height), (4, 4));
    assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
    assert_eq!(&pixels[pixels.len() - 4..], &[255, 0, 0, 255]);
    assert_eq!(ctx.read_pixels(0, 0, 4, 4), [255, 0, 0, 255].repeat(16));

    // Negative control: re-storing an unattached renderbuffer leaves the texture alone.
    let spare = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, spare);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 8, 8);
    let (_, _, after) = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("colour texture");
    assert_eq!(&after[0..4], &[255, 0, 0, 255]);
}

#[test]
fn level_only_texture_attachment_uses_the_level_dims_without_counter_drift() {
    let mut ctx = context(GlApi::WebGl2);
    let baseline = ctx.memory_used_bytes();
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    // Mutable mip completeness requires the full chain for a level-1 attachment.
    for level in 0..6 {
        let dim = (62u32 >> level).max(1);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            level,
            constants::RGBA8,
            dim as i32,
            dim as i32,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
    assert_eq!(
        ctx.textures.get(&tex).expect("texture").base_dims(),
        (62, 62)
    );
    let uploaded = ctx.memory_used_bytes();
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
    assert_eq!(
        (target.width, target.height),
        (31, 31),
        "level 1 dims, not base >> level"
    );
    assert_eq!(
        ctx.memory_used_bytes(),
        uploaded + size_of::<FramebufferObject>() + 31 * 31 * 4
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    ctx.viewport(0, 0, 31, 31);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let pixels = ctx.read_pixels(0, 0, 31, 31);
    assert_eq!(pixels.len(), 31 * 31 * 4);
    assert!(
        pixels
            .chunks_exact(4)
            .all(|pixel| pixel == [0, 0, 255, 255]),
        "every one of the 961 pixels must be cleared"
    );
    // The writeback replaced level 1 at its own size, so the counter did not move.
    assert_eq!(
        ctx.memory_used_bytes(),
        uploaded + size_of::<FramebufferObject>() + 31 * 31 * 4,
        "writeback drifted"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.delete_framebuffer(fbo);
    ctx.delete_texture(tex);
    assert_eq!(
        ctx.memory_used_bytes(),
        baseline,
        "counter did not return to baseline"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn compile_logs_are_capped_and_never_pass_the_budget() {
    let budget = 1024 * 1024;
    let mut ctx = make_context(4, 4, GlApi::WebGl1, false, false, budget);
    let baseline = ctx.memory_used_bytes();

    // `#error` embeds the rest of the line, so one error log can be as large as the source.
    // The two-byte run also puts the 8 KiB cap inside a character, so it must walk back.
    let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
    let mut src = String::from("precision mediump float;\n#error ");
    src.push_str(&"é".repeat(400_000));
    src.push('\n');
    ctx.shader_source(shader, &src);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(!ctx.compile_shader(shader));
    assert!(ctx.memory_used_bytes() <= budget, "counter passed the cap");
    let log = ctx.get_shader_info_log(shader).len();
    assert!(log > 0 && log <= MAX_INFO_LOG_BYTES, "log {log} bytes");
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    ctx.delete_shader(shader);
    assert_eq!(ctx.memory_used_bytes(), baseline, "the capped log leaked");

    // A compile refused for memory keeps no unpriced log, even with no headroom at all.
    let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(
        shader,
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}\n",
    );
    let charged = ctx.memory_used_bytes();
    let filler = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, filler);
    ctx.buffer_data(
        constants::ARRAY_BUFFER,
        &vec![0u8; budget - charged - size_of::<BufferObject>() - 8],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(!ctx.compile_shader(shader));
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert!(ctx.memory_used_bytes() <= budget, "counter passed the cap");
    assert!(
        ctx.get_shader_info_log(shader).is_empty(),
        "the OOM path retained a log"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    ctx.delete_shader(shader);
    ctx.delete_buffer(filler);
    assert_eq!(ctx.memory_used_bytes(), baseline, "0 B leak");
}

pub(super) fn many_uniform_source(count: usize) -> String {
    let mut src = String::from("precision highp float;\n");
    for index in 0..count {
        src.push_str(&format!("uniform float u{index};\n"));
    }
    src.push_str("void main(){gl_FragColor=vec4(u0);}\n");
    src
}

#[test]
fn compile_shader_charges_reflection_and_rejects_past_the_budget() {
    let count = 512usize;
    let src = many_uniform_source(count);
    let mut roomy = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let baseline = roomy.memory_used_bytes();
    let shader = roomy.create_shader(constants::FRAGMENT_SHADER);
    roomy.shader_source(shader, &src);
    assert!(
        roomy.compile_shader(shader),
        "log: {}",
        roomy.get_shader_info_log(shader)
    );
    let charge = roomy.memory_used_bytes() - baseline;
    // The reflection descriptors are charged on top of the packed source, not just the ops.
    let packed = roomy
        .shaders
        .get(&shader)
        .expect("shader")
        .source
        .heap_bytes();
    assert!(
        charge >= packed + count * size_of::<UniformDesc>(),
        "charge {charge} does not cover {packed} bytes of source and {count} uniforms"
    );
    assert_eq!(roomy.memory_used_bytes(), scan_memory(&roomy));

    // A budget one byte short of that charge rejects the compile and keeps no raw IR.
    let mut tight = make_context(4, 4, GlApi::WebGl1, false, false, baseline + charge - 1);
    let shader = tight.create_shader(constants::FRAGMENT_SHADER);
    tight.shader_source(shader, &src);
    assert_eq!(tight.get_error(), constants::NO_ERROR);
    assert!(!tight.compile_shader(shader));
    assert_eq!(tight.get_error(), constants::OUT_OF_MEMORY);
    assert!(!tight.get_shader_compiled(shader));
    assert!(
        tight.shaders.get(&shader).expect("shader").raw.is_none(),
        "raw IR retained"
    );
    assert!(
        !tight.get_shader_info_log(shader).is_empty(),
        "missing error log"
    );
    assert!(tight.memory_used_bytes() <= tight.max_memory_bytes);
    assert_eq!(tight.memory_used_bytes(), scan_memory(&tight));

    // Negative control: the same source one byte over the charge compiles.
    let mut fits = make_context(4, 4, GlApi::WebGl1, false, false, baseline + charge);
    let shader = fits.create_shader(constants::FRAGMENT_SHADER);
    fits.shader_source(shader, &src);
    assert!(fits.compile_shader(shader));
    assert_eq!(fits.get_error(), constants::NO_ERROR);
}

#[test]
fn rejected_draw_releases_rasterizer_scratch_and_keeps_the_cap() {
    let budget = 5 * 1024 * 1024;
    let mut ctx = make_context(1024, 1024, GlApi::WebGl1, false, true, budget);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0)];
    let count = 10_500usize;
    let mut verts = Vec::new();
    for index in 0..count {
        let (x, y) = corners[index % 3];
        verts.extend_from_slice(&x.to_le_bytes());
        verts.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    // The rejected draw's scratch was dropped, which only a replaced `Rasterizer` can show.
    assert!(
        !ctx.rasterizer.last_draw_oom(),
        "rejected draw kept its scratch"
    );
    // The scratch was released, so the same oversized draw is still rejected rather than
    // accepted against the unlimited cap a bare `Rasterizer::new()` would leave behind.
    ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    // A small draw after the release still renders.
    ctx.viewport(0, 0, 4, 4);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
}

/// Builds a 64x64 context whose budget is below one large draw's whole clip transient.
pub(super) fn chunked_draw_context(budget: usize) -> GlContext {
    GlContext::new(ContextConfig {
        width: 64,
        height: 64,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: budget,
    })
    .expect("context")
}

/// Appends `(x, y)` vertex data for `points`.
pub(super) fn push_xy(verts: &mut Vec<u8>, points: &[(f32, f32)]) {
    for &(x, y) in points {
        verts.extend_from_slice(&x.to_le_bytes());
        verts.extend_from_slice(&y.to_le_bytes());
    }
}

/// Asserts two RGBA8 readbacks match, naming the first differing pixel.
pub(super) fn assert_pixels_eq(actual: &[u8], expected: &[u8], context: &str) {
    if actual.len() != expected.len() {
        panic!("{context}: readback lengths differ");
    }
    let diff = actual
        .chunks_exact(4)
        .zip(expected.chunks_exact(4))
        .position(|(a, b)| a != b);
    if let Some(pixel) = diff {
        panic!(
            "{context}: pixel {pixel} differs: {:?} != {:?}",
            &actual[pixel * 4..pixel * 4 + 4],
            &expected[pixel * 4..pixel * 4 + 4]
        );
    }
}

#[test]
fn streams_huge_draws_in_chunks_without_out_of_memory() {
    let mut ctx = chunked_draw_context(8 * 1024 * 1024);
    let budget = ctx.max_memory_bytes;
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             varying vec2 v_pos;\nvoid main(){v_pos=a_pos;\
             gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_pos;\n\
             void main(){gl_FragColor=vec4(v_pos*0.5+0.5,0.25,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let zero_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, zero_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 8]);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    // 20,000 triangles: 100 overlapping bands of 100 triangles across the 64x64 target.
    let mut verts = Vec::new();
    for tri in 0..20_000u32 {
        let y0 = -1.0 + 2.0 * (tri / 100) as f32 / 200.0;
        let x0 = -1.0 + 2.0 * (tri % 100) as f32 / 100.0;
        push_xy(&mut verts, &[(x0, y0), (x0 + 0.04, y0), (x0, y0 + 0.02)]);
    }
    let vertices = verts.len() / 8;
    assert_eq!(vertices, 60_000);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    let mut index_bytes = Vec::new();
    for index in 0..vertices as u32 {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    let index_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
    // Every buffer is staged, so a chunk-sized budget below can force the boundaries
    // without also refusing the uploads it prices against the same cap.
    ctx.max_memory_bytes = 46_000 * GlContext::clip_bytes_per_vert(2);
    let chunk = ctx.draw_chunk_verts();
    assert_eq!(chunk, 46_000);
    assert!(
        vertices > chunk,
        "the whole draw fits one chunk, so chunking is untested"
    );
    assert!(vertices * size_of::<ClipVertex>() > budget);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, vertices as i32);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let chunked = ctx.read_pixels(0, 0, 64, 64);
    assert!(
        chunked.chunks_exact(4).any(|pixel| pixel[2] > 0),
        "nothing rendered"
    );

    // The same triangles in manual 3,000-triangle slices: chunk boundaries must not show.
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let mut first = 0;
    while first < vertices {
        let len = (vertices - first).min(9_000);
        ctx.draw_arrays(constants::TRIANGLES, first as i32, len as i32);
        first += len;
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_pixels_eq(
        &ctx.read_pixels(0, 0, 64, 64),
        &chunked,
        "draw_arrays chunking changed pixels",
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(
        constants::TRIANGLES,
        vertices as i32,
        constants::UNSIGNED_INT,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_pixels_eq(
        &ctx.read_pixels(0, 0, 64, 64),
        &chunked,
        "draw_elements chunking changed pixels",
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    let mut first = 0;
    while first < vertices {
        let len = (vertices - first).min(9_000);
        ctx.draw_elements(
            constants::TRIANGLES,
            len as i32,
            constants::UNSIGNED_INT,
            first * 4,
        );
        first += len;
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_pixels_eq(
        &ctx.read_pixels(0, 0, 64, 64),
        &chunked,
        "draw_elements slices changed pixels",
    );

    // A 12-vertex, 36-index mesh instanced past one batch boundary, so the second
    // instance group starts a fresh raster pass.
    let mut mesh = Vec::new();
    for row in 0..=2u32 {
        for col in 0..=3u32 {
            let x = col as f32 / 3.0 * 0.05 - 0.025;
            let y = row as f32 / 2.0 * 0.05 - 0.025;
            push_xy(&mut mesh, &[(x, y)]);
        }
    }
    let mut mesh_indices = Vec::new();
    for row in 0..2u32 {
        for col in 0..3u32 {
            let base = (row * 4 + col) as u16;
            for index in [base, base + 1, base + 4, base + 1, base + 5, base + 4] {
                mesh_indices.extend_from_slice(&index.to_le_bytes());
            }
        }
    }
    assert_eq!(mesh_indices.len() / 2, 36);
    let instances = (ctx.instanced_batch_verts() / 36 + 8) as u32;
    assert!(
        (instances * 36) as usize > ctx.instanced_batch_verts(),
        "the instances must cross one batch boundary"
    );
    assert!(
        (instances * 36) as usize * size_of::<ClipVertex>() > budget,
        "the instanced transient fits the budget, so this does not exercise chunking"
    );
    let mesh_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, mesh_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &mesh);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    let mut offsets = Vec::new();
    for instance in 0..instances {
        let x = (instance % 61) as f32 * 2.0 / 61.0 - 1.0;
        let y = (instance / 61) as f32 * 2.0 / 61.0 - 1.0;
        push_xy(&mut offsets, &[(x, y)]);
    }
    let offset_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, offset_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &offsets);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    let mesh_index_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, mesh_index_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &mesh_indices);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements_instanced(
        constants::TRIANGLES,
        36,
        constants::UNSIGNED_SHORT,
        0,
        instances as i32,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let instanced = ctx.read_pixels(0, 0, 64, 64);
    assert!(
        instanced.chunks_exact(4).any(|pixel| pixel[2] > 0),
        "no instance rendered"
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    for instance in 0..instances as usize {
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, instance * 8);
        ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 1);
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_pixels_eq(
        &ctx.read_pixels(0, 0, 64, 64),
        &instanced,
        "instanced chunking changed pixels",
    );
}

#[test]
fn chunked_triangle_strip_keeps_winding_across_the_boundary() {
    let mut ctx = chunked_draw_context(4 * 1024 * 1024);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    // Culling turns a parity slip at a chunk boundary into whole missing triangles.
    ctx.enable(constants::CULL_FACE);
    ctx.cull_face(constants::BACK);
    ctx.front_face(constants::CW);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let strip = 20_000usize;
    // The first chunk zigzags across the lower half; the upper half only the second
    // chunk reaches, so a parity slip there leaves it unpainted.
    let split = 17_000usize;
    let mut points = Vec::new();
    for index in 0..strip {
        let x = -1.0 + 2.0 * (index % 200) as f32 / 200.0;
        let upper = index >= split;
        let low = if upper { 0.35 } else { -0.95 };
        let y = if index % 2 == 0 { low } else { low + 0.6 };
        points.push((x, y));
    }
    let mut verts = Vec::new();
    push_xy(&mut verts, &points);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    // The same triangles emitted explicitly: winding must not depend on chunking.
    let mut triangles = Vec::new();
    for i in 0..strip - 2 {
        let (a, b, c) = if i % 2 == 0 {
            (i, i + 1, i + 2)
        } else {
            (i + 1, i, i + 2)
        };
        push_xy(&mut triangles, &[points[a], points[b], points[c]]);
    }
    let tri_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, tri_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &triangles);
    // Both buffers are staged, so a chunk-sized budget below can force the boundary
    // without also refusing the uploads it would price against the same cap.
    ctx.max_memory_bytes = 10_000 * GlContext::clip_bytes_per_vert(0);
    let chunk = ctx.draw_chunk_verts();
    assert_eq!(chunk, 10_000);
    assert!(chunk < strip, "the strip must cross one chunk boundary");

    // Attribute 0 records the buffer bound at the pointer call, so rebind the strip's.
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, strip as i32);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let chunked = ctx.read_pixels(0, 0, 64, 64);
    assert!(
        chunked.chunks_exact(4).any(|pixel| pixel[0] > 200),
        "the strip rendered nothing"
    );
    let top_red = chunked[..64 * 8 * 4]
        .chunks_exact(4)
        .any(|pixel| pixel[0] > 200);
    let bottom_red = chunked[64 * 56 * 4..]
        .chunks_exact(4)
        .any(|pixel| pixel[0] > 200);
    assert!(
        top_red && bottom_red,
        "a chunk boundary left one half of the strip unpainted"
    );

    // The same triangles emitted explicitly: winding must not depend on chunking.
    ctx.bind_buffer(constants::ARRAY_BUFFER, tri_buffer);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, (strip as i32 - 2) * 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_pixels_eq(
        &ctx.read_pixels(0, 0, 64, 64),
        &chunked,
        "strip chunking changed winding",
    );
}

/// The chunk and the instanced batch are priced from the bound program's compact clip
/// stride, so a fixed `ClipVertex` no longer splits a draw into 19 passes.
#[test]
fn compact_stride_sizes_the_draw_chunk_and_the_instanced_batch() {
    let mut ctx = chunked_draw_context(DEFAULT_MAX_MEMORY_BYTES);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_a;\n\
             void main(){v_a=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_a;\n\
             void main(){gl_FragColor=vec4(v_a,0.0,1.0);}",
    );
    ctx.use_program(prog);
    // 5 header floats plus one float per varying slot, never the 276-byte `ClipVertex`.
    assert_eq!(GlContext::clip_bytes_per_vert(0), 20);
    assert_eq!(GlContext::clip_bytes_per_vert(2), 28);
    assert_eq!(GlContext::clip_bytes_per_vert(8), 52);
    assert!(size_of::<ClipVertex>() > 9 * GlContext::clip_bytes_per_vert(2));
    // 4 MiB of 28-byte vertices is 149,796, past the vertex cap the cache tolerates.
    assert_eq!(ctx.draw_chunk_verts(), MAX_DRAW_CHUNK_VERTS);
    // The 5 MiB instanced transient binds the same way.
    assert_eq!(ctx.instanced_batch_verts(), MAX_DRAW_CHUNK_VERTS);
    // A budget under both caps scales the chunk and the batch with it.
    ctx.max_memory_bytes = 46_000 * GlContext::clip_bytes_per_vert(2);
    assert_eq!(ctx.draw_chunk_verts(), 46_000);
    assert_eq!(ctx.instanced_batch_verts(), 46_000);
}

/// Throughput probe for the shape the compact chunking targets: 100k triangles through a
/// `dFdx`/`dFdy` normal-map shader with additive `SRC_ALPHA`/`ONE` blending, exact quality.
/// Ignored by default because it is a timing run.
#[test]
#[ignore = "throughput measurement; run with --ignored --nocapture"]
fn chunked_100k_triangle_frame_throughput() {
    use std::time::Instant;
    let mut ctx = chunked_draw_context(DEFAULT_MAX_MEMORY_BYTES);
    ctx.enable_extension("OES_standard_derivatives");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec3 a_pos;\nattribute vec3 a_nrm;\n\
             varying vec3 v_nrm;\nvarying vec3 v_pos;\n\
             void main(){v_nrm=a_nrm;v_pos=a_pos;gl_Position=vec4(a_pos,1.0);}",
        "#extension GL_OES_standard_derivatives : require\nprecision highp float;\n\
             varying vec3 v_nrm;\nvarying vec3 v_pos;\n\
             void main(){\n\
               vec3 d = dFdx(v_pos) + dFdy(v_pos);\n\
               vec3 n = normalize(v_nrm + d);\n\
               gl_FragColor = vec4(n * 0.5 + 0.5, 0.5);\n\
             }",
    );
    ctx.use_program(prog);
    ctx.enable(constants::BLEND);
    ctx.blend_func(constants::SRC_ALPHA, constants::ONE);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    // 100k triangles over the 64x64 target, three attributes interleaved per vertex.
    let triangles = 100_000u32;
    let mut verts = Vec::with_capacity(triangles as usize * 3 * 24);
    let mut push = |x: f32, y: f32, z: f32, n: [f32; 3]| {
        for value in [x, y, z, n[0], n[1], n[2]] {
            verts.extend_from_slice(&value.to_le_bytes());
        }
    };
    for tri in 0..triangles {
        let x = -1.0 + 2.0 * (tri % 200) as f32 / 200.0;
        let y = -1.0 + 2.0 * (tri / 200 % 200) as f32 / 200.0;
        push(x, y, 0.0, [0.0, 0.0, 1.0]);
        push(x + 0.01, y, 0.0, [0.0, 0.0, 1.0]);
        push(x, y + 0.01, 0.0, [0.0, 0.0, 1.0]);
    }
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    let vertices = (triangles * 3) as i32;
    let frame = |ctx: &mut GlContext| {
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, vertices);
    };
    for _ in 0..2 {
        frame(&mut ctx);
    }
    let before = ctx.rasterizer.raster_passes;
    let start = Instant::now();
    for _ in 0..5 {
        frame(&mut ctx);
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0 / 5.0;
    let passes = (ctx.rasterizer.raster_passes - before) / 5;
    println!(
        "100k-tri dFdx + SrcAlphaOne at 64x64: chunk {} verts, {passes} raster passes/frame, \
             {elapsed:.2} ms/frame",
        ctx.draw_chunk_verts()
    );
}

#[test]
fn end_frame_leaves_no_pending_work() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert!(ctx.take_dirty());
    ctx.end_frame();
    assert!(
        !ctx.take_dirty(),
        "end_frame re-dirtied an already-presented buffer"
    );
    // A draw after the present re-arms the gate.
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert!(ctx.take_dirty());

    // Negative control: a preserved buffer is not cleared, so it stays presented.
    let mut keep = GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: true,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    keep.clear_color(1.0, 0.0, 0.0, 1.0);
    keep.clear(constants::COLOR_BUFFER_BIT);
    assert!(keep.take_dirty());
    keep.end_frame();
    assert!(!keep.take_dirty());
    assert_eq!(&keep.framebuffer_rgba8()[0..4], &[255, 0, 0, 255]);
}

#[test]
fn every_advertised_max_pname_is_answered() {
    let mut ctx = context(GlApi::WebGl2);
    for (pname, expected) in [
        (constants::MAX_VERTEX_ATTRIBS, 16),
        (constants::MAX_VERTEX_UNIFORM_VECTORS, 256),
        (constants::MAX_FRAGMENT_UNIFORM_VECTORS, 224),
        (constants::MAX_VARYING_VECTORS, 16),
        (constants::MAX_TEXTURE_IMAGE_UNITS, 16),
        (constants::MAX_VERTEX_TEXTURE_IMAGE_UNITS, 16),
        (constants::MAX_COMBINED_TEXTURE_IMAGE_UNITS, 32),
        (constants::MAX_DRAW_BUFFERS, 4),
        (constants::MAX_COLOR_ATTACHMENTS, 4),
        (constants::MAX_UNIFORM_BUFFER_BINDINGS, 24),
    ] {
        assert_eq!(
            ctx.get_parameter(pname),
            ParameterValue::Int(expected),
            "pname 0x{pname:04X}"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "pname 0x{pname:04X}");
    }
    // An unknown pname is `INVALID_ENUM` and never invents a value.
    assert_eq!(ctx.get_parameter(0x1234_5678), ParameterValue::Unsupported);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn shader_precision_format_answers_float_and_int_limits() {
    let mut ctx = context(GlApi::WebGl2);
    for precision in [
        constants::LOW_FLOAT,
        constants::MEDIUM_FLOAT,
        constants::HIGH_FLOAT,
    ] {
        assert_eq!(
            ctx.get_shader_precision_format(constants::FRAGMENT_SHADER, precision),
            Some((127, 127, 23))
        );
        assert_eq!(
            ctx.get_shader_precision_format(constants::VERTEX_SHADER, precision),
            Some((127, 127, 23))
        );
    }
    for precision in [
        constants::LOW_INT,
        constants::MEDIUM_INT,
        constants::HIGH_INT,
    ] {
        assert_eq!(
            ctx.get_shader_precision_format(constants::FRAGMENT_SHADER, precision),
            Some((31, 30, 0))
        );
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    // Negative controls: an unknown precision or shader type is `INVALID_ENUM`.
    assert_eq!(
        ctx.get_shader_precision_format(constants::VERTEX_SHADER, 0x1234),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_shader_precision_format(constants::TEXTURE_2D, constants::HIGH_FLOAT),
        None
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn supported_extensions_and_context_loss_are_stable() {
    let webgl1 = context(GlApi::WebGl1);
    assert!(!webgl1.is_context_lost());
    let extensions = webgl1.get_supported_extensions();
    for name in [
        "OES_standard_derivatives",
        "EXT_shader_texture_lod",
        "OES_vertex_array_object",
        "ANGLE_instanced_arrays",
        "WEBGL_draw_buffers",
        "OES_texture_float",
        "OES_texture_half_float",
        "OES_texture_float_linear",
        "EXT_color_buffer_half_float",
        "WEBGL_depth_texture",
        "OES_element_index_uint",
        "EXT_frag_depth",
        "EXT_sRGB",
        "WEBGL_lose_context",
    ] {
        assert!(extensions.contains(&name), "missing {name}");
    }
    // WebGL 2 core includes the WebGL 1 list, so only the float-render and loss extensions
    // remain, plus linear filtering for float textures.
    let webgl2 = context(GlApi::WebGl2);
    assert_eq!(
        webgl2.get_supported_extensions(),
        &[
            "EXT_color_buffer_float",
            "EXT_color_buffer_half_float",
            "OES_texture_float_linear",
            "WEBGL_lose_context",
            "WEBGL_compressed_texture_s3tc",
            "WEBGL_compressed_texture_s3tc_srgb",
            "EXT_texture_compression_rgtc",
        ]
    );
    assert!(!webgl2.is_context_lost());
}

#[test]
fn tex_image_2d_above_level_zero_keeps_the_counter_exact() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        2,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(ctx.textures.get(&tex).expect("texture").mip_count() >= 3);
    // Whatever the allocator materializes for the missing lower levels, the counter is exact.
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn tex_sub_image_2d_charges_the_packed_level_promotion() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let baseline = ctx.memory_used_bytes();
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R8,
        512,
        512,
        constants::RED,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let uploaded = ctx.memory_used_bytes();
    // A 512x512 R8 level is packed to one byte per texel: 256 KiB.
    assert_eq!(uploaded - baseline, 512 * 512);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RED,
        constants::UNSIGNED_BYTE,
        &[200],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    // The partial write expands the level to RGBA8, so the counter charges 4 B/texel.
    assert_eq!(ctx.memory_used_bytes() - uploaded, 512 * 512 * 3);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // Negative control: an already-expanded RGBA8 level has no promotion delta.
    let rgba = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgba);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        512,
        512,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let before = ctx.memory_used_bytes();
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[1, 2, 3, 255],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.memory_used_bytes(),
        before,
        "an RGBA8 partial write must not move the counter"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn tex_sub_image_2d_refuses_a_promotion_over_the_budget() {
    let budget = 2 * 1024 * 1024;
    let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, budget);
    // Fill most of the budget so the R8 promotion's extra bytes exceed the cap.
    for size in [512, 64] {
        let filler = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, filler);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            size,
            size,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "filler {size}");
    }
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R8,
        512,
        512,
        constants::RED,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let packed = ctx.memory_used_bytes();
    assert!(packed <= budget, "the packed upload fits");
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RED,
        constants::UNSIGNED_BYTE,
        &[200],
    );
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(
        ctx.memory_used_bytes(),
        packed,
        "a refused promotion must not charge"
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    // The level keeps its packed one-byte storage, so the write left it untouched.
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(texture.level_bytes(0, 0), 512 * 512);
}

/// `setup_state_stable` must be decided on the wide op stream, before `compact_for_program`
/// empties it into `fast_ops`, or a program whose draw ops rewrite a uniform register looks
/// stable and the second draw reuses its stale setup. The draw below only reads its uniform,
/// so its setup is stable and both draws must still agree.
#[test]
fn unstable_setup_reruns_init_draw_on_every_draw() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nuniform float u_n;\n\
             varying vec4 v;\nvoid main(){float n=u_n;n=n+1.0;\
             v=vec4(n*0.25,0.0,0.0,1.0);gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec4 v;\nvoid main(){gl_FragColor=v;}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let n = ctx.get_uniform_location(prog, "u_n");
    assert!(n >= 0);
    ctx.uniform1f(n, 1.0);
    let program = ctx.programs.get(&prog).expect("program");
    assert!(
        program.vs_setup_stable,
        "the draw stream leaves every setup register alone"
    );
    let compiled = program.compiled.as_ref().expect("compiled");
    assert!(
        compiled.vs.ops.is_empty(),
        "link must fold the wide stream into fast_ops"
    );
    assert!(
        compiled.vs.fast_ops.is_some(),
        "link must fold the wide stream into fast_ops"
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let first = center_pixel(&mut ctx);
    assert_eq!(
        first[1..],
        [0, 0, 255],
        "n = 2.0 leaves only the red channel"
    );
    assert!(first[0] > 0, "n = 2.0 must reach the varying");
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        first,
        "draw two must re-run init_draw instead of reusing stale setup"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    // A body that does rewrite a setup register is what makes the state unstable.
    let raw = RawShader {
        stage: ShaderStage::Vertex,
        ops: vec![
            Op::Add { dst: 0, a: 0, b: 1 },
            Op::StoreOutput { slot: 0, src: 0 },
        ],
        num_regs: 2,
        const_inits: vec![(1, 1.0)],
        uniform_inits: vec![(0, 0)],
        one_reg: 0,
        reflection: ShaderReflection::default(),
    };
    let unstable = opt::optimize_and_verify(raw).expect("optimizes");
    assert!(
        !setup_state_stable(&unstable),
        "a body that rewrites a uniform register makes the setup unstable: {:?}",
        unstable.ops
    );
}

#[test]
fn red_and_r32f_uploads_expand_alpha_to_one() {
    let mut ctx = context(GlApi::WebGl2);
    let r8 = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, r8);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R8,
        1,
        1,
        constants::RED,
        constants::UNSIGNED_BYTE,
        Some(&[128]),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, bytes) = ctx.textures.get(&r8).unwrap().copy_rgba8(0, 0).unwrap();
    assert_eq!(bytes, vec![128, 0, 0, 255], "RED expands alpha to one");

    let r32f = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, r32f);
    let value = 0.5f32.to_le_bytes();
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::R32F,
        1,
        1,
        constants::RED,
        constants::FLOAT,
        Some(&value),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let (_, _, bytes) = ctx.textures.get(&r32f).unwrap().copy_rgba8(0, 0).unwrap();
    assert_eq!(bytes[0], 128);
    assert_eq!(bytes[3], 255, "R32F expands alpha to one");
}

#[test]
fn srgb8_alpha8_texture_attaches_to_a_framebuffer() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB8_ALPHA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[
            64, 128, 192, 255, 64, 128, 192, 255, 64, 128, 192, 255, 64, 128, 192, 255,
        ]),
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
    let attachment = ctx.framebuffers.get(&fbo).unwrap().colors[0].unwrap();
    assert_eq!(
        ctx.attachment_color_format(&attachment),
        ColorFormat::Srgb8Alpha8,
        "an sRGB texture keeps its sRGB color format in the FBO"
    );
    ctx.clear_color(0.5, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn tex_2d_array_layers_attach_through_framebuffer_texture_layer() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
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
    assert_eq!(ctx.textures.get(&tex).unwrap().level_depth(0, 0), 2);

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex,
        0,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    // Unbinding leaves the shadow plane pending until a sync or sample uploads it.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let mut layer = vec![0u8; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&tex)
        .unwrap()
        .copy_layer_rgba8_flipped(0, 1, &mut layer));
    assert_eq!(
        &layer[0..4],
        &[255, 0, 0, 255],
        "layer 1 receives the clear"
    );
    let mut layer0 = vec![0u8; 2 * 2 * 4];
    assert!(ctx
        .textures
        .get(&tex)
        .unwrap()
        .copy_layer_rgba8_flipped(0, 0, &mut layer0));
    assert_eq!(&layer0[0..4], &[0, 0, 0, 0], "layer 0 stays untouched");

    // An out-of-range layer attaches without error but makes the FBO incomplete.
    let other = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, other);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex,
        0,
        2,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    // Negative control: a valid layer stays complete.
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        tex,
        0,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
}

#[test]
fn tex_3d_uploads_and_samples_the_first_slice() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    let texels = [255u8, 0, 0, 255, 0, 255, 0, 255];
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        1,
        1,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&texels),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).unwrap();
    assert_eq!(texture.level_depth(0, 0), 2);

    // Slice 0 is the red texel; a 2D lookup at (0.5, 0.5) samples that first image.
    let mut state = texture.sampler;
    state.min_filter = FilterMode::Nearest;
    state.mag_filter = FilterMode::Nearest;
    state.wrap_s = WrapMode::ClampToEdge;
    state.wrap_t = WrapMode::ClampToEdge;
    let u = crate::math::Lane4::splat_f32(0.5);
    let v = crate::math::Lane4::splat_f32(0.5);
    let out = texture.sample_2d(&state, u, v);
    let rgba: Vec<f32> = out.iter().map(|lane| lane.to_f32s()[0]).collect();
    assert!(close(rgba[0], 1.0), "slice 0 is red: {rgba:?}");
    assert!(close(rgba[1], 0.0), "slice 0 is red: {rgba:?}");
}

pub(super) fn depth_stencil_texture(ctx: &mut GlContext) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH24_STENCIL8,
        4,
        4,
        constants::DEPTH_STENCIL,
        constants::UNSIGNED_INT_24_8,
        None,
    );
    tex
}

#[test]
fn depth24_stencil8_texture_blits_depth_to_another_framebuffer() {
    let mut ctx = context(GlApi::WebGl2);
    let src_tex = depth_stencil_texture(&mut ctx);
    let src_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, src_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        src_tex,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);

    let dst_tex = depth_stencil_texture(&mut ctx);
    let dst_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, dst_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        dst_tex,
        0,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, src_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst_fbo);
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
    let depth = ctx
        .framebuffers
        .get(&dst_fbo)
        .unwrap()
        .target
        .depth
        .as_ref()
        .unwrap();
    assert!(
        close(depth[0], 0.25),
        "depth blit copies the source depth: {}",
        depth[0]
    );

    // GLES 3.0 rejects a depth blit with LINEAR filtering.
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
        constants::LINEAR,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn read_pixels_typed_reads_float_rgba_with_pack_row_length() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 4);
    let bytes = ctx.read_pixels_typed(0, 0, 2, 2, constants::RGBA, constants::FLOAT);
    // Two rows of a four-texel stride, four f32 channels per texel.
    assert_eq!(bytes.len(), 4 * 4 * 4 * 2);
    let first = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let second = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
    assert!((first - 0.25).abs() < 0.01, "red channel {first}");
    assert!((second - 0.5).abs() < 0.01, "green channel {second}");
    // The unified readback classifies an unreadable format as INVALID_ENUM.
    ctx.read_pixels_typed(0, 0, 1, 1, constants::DEPTH_COMPONENT, constants::FLOAT);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn multisample_renderbuffer_storage_validates_samples_and_reports_them() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::MAX_SAMPLES),
        ParameterValue::Int(4)
    );
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, constants::RENDERBUFFER_SAMPLES),
        ParameterValue::Int(4)
    );
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 8, constants::RGBA8, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 1, 0x1234, 4, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, constants::RENDERBUFFER_SAMPLES),
        ParameterValue::Int(4),
        "a rejected store keeps the previous sample count"
    );
}

#[test]
fn int_2_10_10_10_rev_attributes_decode_normalized() {
    // x = 511, y = 0, z = 0, w = 1 (2-bit signed), packed into one little-endian word.
    let word = 511u32 | (1u32 << 30);
    let bytes = word.to_le_bytes();
    let attrib = ResolvedAttrib {
        slot: 0,
        enabled: true,
        generic: [0.0; 4],
        data_index: 0,
        size: 4,
        comp_size: 4,
        stride: 4,
        offset: 0,
        ty: constants::INT_2_10_10_10_REV,
        normalized: true,
        divisor: 0,
        is_float: false,
        integer_input: false,
    };
    let mut data_slices: [&[u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
    data_slices[0] = &bytes;
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    GlContext::fetch_attrib_inputs_instanced(
        &[attrib],
        &[],
        &data_slices,
        &[0; 16],
        &[0; 16],
        LaneRuns::classify(&[0; 16]),
        &mut inputs,
    );
    let lanes: Vec<f32> = (0..4).map(|c| inputs[c].to_array()[0]).collect();
    assert!(
        close(lanes[0], 1.0),
        "signed x=511 normalizes to 1: {lanes:?}"
    );
    assert!(close(lanes[1], 0.0), "y is zero: {lanes:?}");
    assert!(close(lanes[2], 0.0), "z is zero: {lanes:?}");
    assert!(
        close(lanes[3], 1.0),
        "signed w=1 normalizes to 1: {lanes:?}"
    );
}

#[test]
fn force_context_loss_stops_draws_until_restored() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let before = ctx.framebuffer_rgba8()[0..4].to_vec();
    ctx.force_context_loss();
    assert!(ctx.is_context_lost());
    assert_eq!(ctx.get_error(), constants::CONTEXT_LOST_WEBGL);
    assert!(
        ctx.read_pixels(0, 0, 1, 1).is_empty(),
        "a lost context reads nothing"
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(
        &ctx.framebuffer_rgba8()[0..4],
        &before[..],
        "clear is a no-op"
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_SIZE),
        ParameterValue::Unsupported
    );
    ctx.restore_context();
    assert!(!ctx.is_context_lost());
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(&ctx.framebuffer_rgba8()[0..3], &[255, 0, 0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn framebuffer_rejects_non_renderable_and_incomplete_mip_attachments() {
    let mut ctx = context(GlApi::WebGl2);
    for internal in [
        constants::ALPHA,
        constants::LUMINANCE,
        constants::LUMINANCE_ALPHA,
    ] {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            internal,
            2,
            2,
            internal,
            constants::UNSIGNED_BYTE,
            None,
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
            constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            "format {internal:#x} must not be color-renderable"
        );
    }

    // Mutable textures need the full chain up to q when attaching a non-base level.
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
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        2,
        2,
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
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        2,
        constants::RGBA8,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    // Negative control: the base level alone is complete.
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

    let mismatch = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, mismatch);
    for (level, dim) in [(0, 4), (1, 2), (2, 2)] {
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            level,
            constants::RGBA8,
            dim,
            dim,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
    let bad_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, bad_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        mismatch,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );

    // Immutable storage only requires the attached level to exist.
    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 4, 4);
    let imm_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, imm_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        immutable,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        immutable,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    let two_levels = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, two_levels);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 2, constants::RGBA8, 4, 4);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        two_levels,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
}

#[test]
fn color_attachment_formats_mask_alpha_and_quantize_packed_targets() {
    let mut ctx = context(GlApi::WebGl2);
    let render = |ctx: &mut GlContext, internal: u32, format: u32, ty: u32, clear: [f32; 4]| {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 1, 1, format, ty, None);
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
        ctx.clear_color(clear[0], clear[1], clear[2], clear[3]);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let read = ctx.read_pixels(0, 0, 1, 1);
        ctx.sync_framebuffer(fbo);
        let (_, _, synced) = ctx
            .textures
            .get(&tex)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("synced attachment");
        (read, synced)
    };

    let (read, synced) = render(
        &mut ctx,
        constants::RGB8,
        constants::RGB,
        constants::UNSIGNED_BYTE,
        [0.25, 0.5, 0.75, 0.0],
    );
    assert_eq!(read[3], 255, "RGB8 readPixels alpha must be opaque");
    assert_eq!(&synced[..4], &[64, 128, 191, 255]);

    let (read, synced) = render(
        &mut ctx,
        constants::RGB565,
        constants::RGB,
        constants::UNSIGNED_SHORT_5_6_5,
        [0.25, 0.5, 0.75, 0.0],
    );
    assert_eq!(read, vec![66, 130, 189, 255]);
    assert_eq!(&synced[..4], &[66, 130, 189, 255]);

    let (read, synced) = render(
        &mut ctx,
        constants::RGBA4,
        constants::RGBA,
        constants::UNSIGNED_SHORT_4_4_4_4,
        [0.25, 0.5, 0.75, 0.5],
    );
    assert_eq!(read, vec![68, 136, 187, 136]);
    assert_eq!(&synced[..4], &[68, 136, 187, 136]);

    let (read, synced) = render(
        &mut ctx,
        constants::RGB5_A1,
        constants::RGBA,
        constants::UNSIGNED_SHORT_5_5_5_1,
        [0.25, 0.5, 0.75, 0.5],
    );
    assert_eq!(read, vec![66, 132, 189, 255]);
    assert_eq!(&synced[..4], &[66, 132, 189, 255]);
}

#[test]
fn draw_feedback_loop_uses_complete_texture_sampled_mip_range() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
         uniform sampler2D u_tex;\nout vec4 fragColor;\n\
         void main(){fragColor=texture(u_tex, v_uv);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);

    // Complete texture attached to the draw FBO and sampled at its base level.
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
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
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
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: incomplete texture attached to the draw FBO is never a feedback loop.
    let incomplete = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, incomplete);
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
    let inc_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, inc_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        incomplete,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Negative control: the attached mip is outside the sampled range.
    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 2, constants::RGBA8, 4, 4);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 0);
    let imm_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, imm_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        immutable,
        1,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Incomplete FBO takes precedence over the feedback-loop error.
    let luminance = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, luminance);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::LUMINANCE,
        4,
        4,
        constants::LUMINANCE,
        constants::UNSIGNED_BYTE,
        None,
    );
    let lum_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, lum_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        luminance,
        0,
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
}

#[test]
fn immutable_tex_draw_feedback_clamps_base_and_max_level() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
         uniform sampler2D u_tex;\nout vec4 fragColor;\n\
         void main(){fragColor=texture(u_tex, v_uv);}",
    );
    ctx.use_program(prog);
    ctx.uniform1i(ctx.get_uniform_location(prog, "u_tex"), 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);

    // Immutable levels=3 clamps [:3, :2] to [2, 2], so attaching level 2 feeds back.
    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 3, constants::RGBA8, 4, 4);
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 3);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        immutable,
        2,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Mutable textures keep the raw range, so base 3 > max 2 stays incomplete and is skipped.
    let mutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, mutable);
    for (level, size) in [(0, 4), (1, 2), (2, 1)] {
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            level,
            constants::RGBA8,
            size,
            size,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
    }
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 3);
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_MAX_LEVEL, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&mutable).expect("mutable texture");
    assert_eq!(
        super::super::draw::sampled_texture_complete_range(texture, &texture.sampler),
        None
    );
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

pub(super) fn attach_test_renderbuffer(
    ctx: &mut GlContext,
    attachment: u32,
    format: u32,
    width: i32,
    height: i32,
) -> u32 {
    let renderbuffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, renderbuffer);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, format, width, height);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        attachment,
        constants::RENDERBUFFER,
        renderbuffer,
    );
    renderbuffer
}

fn test_texture_2d(ctx: &mut GlContext, internal: u32, format: u32, ty: u32, size: i32) -> u32 {
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        internal,
        size,
        size,
        format,
        ty,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {internal:#x}");
    texture
}

#[test]
fn blit_skips_out_of_bounds_sources_and_clamps_linear_edges() {
    let mut ctx = context(GlApi::WebGl2);
    let src = test_texture_2d(
        &mut ctx,
        constants::RGBA8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
    );
    // Replace the 1x1 upload with a 3x1 strip whose channels identify each texel.
    ctx.bind_texture(constants::TEXTURE_2D, src);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        3,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255]),
    );
    let src_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, src_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        src,
        0,
    );
    let dst = test_texture_2d(
        &mut ctx,
        constants::RGBA8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
    );
    ctx.bind_texture(constants::TEXTURE_2D, dst);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let dst_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, dst_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        dst,
        0,
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, src_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, dst_fbo);
    ctx.blit_framebuffer(
        -1,
        0,
        2,
        1,
        0,
        0,
        3,
        1,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, dst_fbo);
    let nearest = ctx.read_pixels(0, 0, 4, 1);
    assert_eq!(&nearest[0..4], &[0, 0, 0, 255], "left edge untouched");
    assert_eq!(&nearest[4..8], &[10, 20, 30, 255]);
    assert_eq!(&nearest[8..12], &[40, 50, 60, 255]);
    assert_eq!(&nearest[12..16], &[0, 0, 0, 255], "right edge untouched");

    // Exact 2x LINEAR upscale clamps taps to the window's first and last texels.
    let edge_src = test_texture_2d(
        &mut ctx,
        constants::RGBA8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
    );
    ctx.bind_texture(constants::TEXTURE_2D, edge_src);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[40, 0, 0, 255, 200, 0, 0, 255]),
    );
    let edge_src_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, edge_src_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        edge_src,
        0,
    );
    let edge_dst = test_texture_2d(
        &mut ctx,
        constants::RGBA8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        1,
    );
    ctx.bind_texture(constants::TEXTURE_2D, edge_dst);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        4,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let edge_dst_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, edge_dst_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        edge_dst,
        0,
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, edge_src_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, edge_dst_fbo);
    ctx.blit_framebuffer(
        0,
        0,
        2,
        1,
        0,
        0,
        4,
        1,
        constants::COLOR_BUFFER_BIT,
        constants::LINEAR,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, edge_dst_fbo);
    let linear = ctx.read_pixels(0, 0, 4, 1);
    let reds: Vec<u8> = linear.chunks_exact(4).map(|px| px[0]).collect();
    assert_eq!(reds, vec![40, 80, 160, 200], "clamped 2x edges");
    assert!(linear.chunks_exact(4).all(|px| px[3] == 255));
}

#[test]
fn renderbuffer_default_and_depth_stencil_attachment_completeness() {
    let mut ctx = context(GlApi::WebGl2);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    assert_eq!(
        ctx.get_renderbuffer_parameter(
            constants::RENDERBUFFER,
            constants::RENDERBUFFER_INTERNAL_FORMAT
        ),
        ParameterValue::Int(constants::RGBA4 as i32)
    );
    assert_eq!(
        ctx.get_renderbuffer_parameter(constants::RENDERBUFFER, constants::RENDERBUFFER_WIDTH),
        ParameterValue::Int(0)
    );

    for format in [
        constants::DEPTH_COMPONENT16,
        constants::DEPTH_COMPONENT24,
        constants::DEPTH_COMPONENT32F,
    ] {
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        attach_test_renderbuffer(
            &mut ctx,
            constants::COLOR_ATTACHMENT0,
            constants::RGBA8,
            4,
            4,
        );
        attach_test_renderbuffer(&mut ctx, constants::STENCIL_ATTACHMENT, format, 4, 4);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            "depth-only renderbuffer {format:#x} must not back stencil"
        );
    }

    // Pure-stencil renderbuffers cannot back depth, and depth-stencil ones cover both.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA8,
        4,
        4,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::STENCIL_INDEX8,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA8,
        4,
        4,
    );
    let depth_stencil = attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH24_STENCIL8,
        4,
        4,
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

    // Mixed sample counts are an incomplete multisample framebuffer.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let ms_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, ms_rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 4, 4);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        ms_rb,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_MULTISAMPLE
    );

    // Texture attachment point rules reject non-renderable color and depth textures.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let snorm = test_texture_2d(
        &mut ctx,
        constants::RGB8_SNORM,
        constants::RGB,
        constants::BYTE,
        4,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        snorm,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let color_float = test_texture_2d(
        &mut ctx,
        constants::RGBA32F,
        constants::RGBA,
        constants::FLOAT,
        4,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        color_float,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let depth_only = test_texture_2d(
        &mut ctx,
        constants::DEPTH_COMPONENT24,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_INT,
        4,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        constants::TEXTURE_2D,
        depth_only,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );

    // Detaching with a wildly high level is legal; the attachment becomes empty.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        depth_only,
        1000,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        0,
        1000,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE
        ),
        ParameterValue::Int(constants::NONE as i32)
    );
}

#[test]
fn read_pixels_validates_pairs_and_preserves_untouched_bytes() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let mut out = [9u8; 12];
    let written = ctx.read_pixels_into(
        -1,
        0,
        3,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &mut out,
    );
    assert_eq!(written, 12);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(&out[0..4], &[9; 4], "out-of-bounds pixel untouched");
    assert_eq!(&out[4..12], &[255, 0, 0, 255, 255, 0, 0, 255]);

    let pbo = ctx.create_buffer();
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, pbo);
    ctx.buffer_data(constants::PIXEL_PACK_BUFFER, &[9u8; 12]);
    ctx.read_pixels_to_pbo(-1, 0, 3, 1, constants::RGBA, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let data = &ctx.buffers.get(&pbo).expect("pbo").data;
    assert_eq!(&data[0..4], &[9; 4], "out-of-bounds PBO pixel untouched");
    assert_eq!(&data[4..12], &[255, 0, 0, 255, 255, 0, 0, 255]);
    ctx.bind_buffer(constants::PIXEL_PACK_BUFFER, 0);

    // PACK_SKIP_PIXELS + width beyond PACK_ROW_LENGTH is an invalid pack layout.
    ctx.pixel_storei(constants::PACK_SKIP_PIXELS, 1);
    let mut small = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            3,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.pixel_storei(constants::PACK_SKIP_PIXELS, 0);

    // Invalid enums are INVALID_ENUM; valid enums in unsupported pairs are INVALID_OPERATION.
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::LUMINANCE,
            constants::UNSIGNED_BYTE,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_INT_24_8,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_SHORT_4_4_4_4,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // FBO attachment compatibility: packed 2_10_10_10 read from RGB10_A2, FLOAT rejected.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGB10_A2,
        4,
        4,
    );
    ctx.clear_color(0.7, 0.0, 0.5, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut packed = [0u8; 4];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_INT_2_10_10_10_REV,
            &mut packed
        ),
        4
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let word = u32::from_le_bytes(packed);
    let red = word & 0x3ff;
    let blue = (word >> 20) & 0x3ff;
    let alpha = word >> 30;
    assert!(red.abs_diff(716) <= 2, "red {red}");
    assert!(blue.abs_diff(512) <= 2, "blue {blue}");
    assert_eq!(alpha, 3);

    let mut float_out = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::FLOAT,
            &mut float_out
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn blit_rejects_multisampled_draws_and_validates_multisampled_reads() {
    let mut ctx = context(GlApi::WebGl2);
    let source = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, source);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA8,
        4,
        4,
    );
    let ms_source = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, ms_source);
    let ms_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, ms_rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 4, 4);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        ms_rb,
    );
    let destination = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, destination);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA8,
        8,
        8,
    );

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, source);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, ms_source);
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

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, ms_source);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, destination);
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
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        1,
        0,
        5,
        4,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        0,
        0,
        8,
        8,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let srgb_destination = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, srgb_destination);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::SRGB8_ALPHA8,
        4,
        4,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, ms_source);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, srgb_destination);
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

    // readPixels on a multisampled read framebuffer is INVALID_OPERATION.
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, ms_source);
    let mut pixel = [0u8; 4];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &mut pixel
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn webgl1_unsized_float_and_half_float_targets_keep_float_precision() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("OES_texture_float");
    let values = [0.0f32, 0.25, 0.5, 0.75];
    let mut float_bytes = Vec::new();
    for value in values {
        float_bytes.extend_from_slice(&value.to_le_bytes());
    }
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::FLOAT,
        Some(&float_bytes),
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
    let attachment = ctx.framebuffers.get(&fbo).unwrap().colors[0].unwrap();
    assert_eq!(
        ctx.attachment_color_format(&attachment),
        ColorFormat::Rgba32F
    );
    let mut out = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut out),
        16
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for (index, expected) in values.iter().enumerate() {
        let at = index * 4;
        let got = f32::from_le_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]);
        assert_eq!(got, *expected, "float channel {index}");
    }

    // Half-float unsized textures use the same float render target and FLOAT readback.
    ctx.enable_extension("OES_texture_half_float");
    let half: [u16; 4] = [0x0000, 0x3400, 0x3800, 0x3A00];
    let mut half_bytes = Vec::new();
    for bits in half {
        half_bytes.extend_from_slice(&bits.to_le_bytes());
    }
    let half_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, half_tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        1,
        1,
        constants::RGBA,
        constants::HALF_FLOAT_OES,
        Some(&half_bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        half_tex,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    let half_attachment = ctx.framebuffers.get(&fbo).unwrap().colors[0].unwrap();
    assert_eq!(
        ctx.attachment_color_format(&half_attachment),
        ColorFormat::Rgba32F
    );
    let mut half_out = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut half_out),
        16
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for (index, expected) in [0.0f32, 0.25, 0.5, 0.75].iter().enumerate() {
        let at = index * 4;
        let got = f32::from_le_bytes([
            half_out[at],
            half_out[at + 1],
            half_out[at + 2],
            half_out[at + 3],
        ]);
        assert_eq!(got, *expected, "half-float channel {index}");
    }

    // Negative control: LUMINANCE float attachments stay non-color-renderable.
    let lum = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, lum);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::LUMINANCE,
        1,
        1,
        constants::LUMINANCE,
        constants::FLOAT,
        None,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        lum,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
}

#[test]
fn webgl1_ext_srgb_formats_gate_on_extension_and_report_color_encoding() {
    let mut ctx = context(GlApi::WebGl1);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB_EXT,
        2,
        2,
        constants::SRGB_EXT,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB8_ALPHA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    ctx.enable_extension("EXT_sRGB");
    let srgb_ext = EnabledExtensions {
        ext_srgb: true,
        ..EnabledExtensions::default()
    };
    for (internal, format) in [
        (constants::SRGB_EXT, constants::SRGB_EXT),
        (constants::SRGB_ALPHA_EXT, constants::SRGB_ALPHA_EXT),
    ] {
        assert_eq!(
            format_validation::validate_tex_image_format(
                GlApi::WebGl1,
                &srgb_ext,
                internal,
                format,
                constants::UNSIGNED_BYTE
            ),
            Ok(())
        );
    }
    assert_eq!(
        format_validation::validate_renderbuffer_internal_format(
            GlApi::WebGl1,
            &srgb_ext,
            constants::SRGB8_ALPHA8
        ),
        Ok(())
    );
    assert_eq!(
        format_validation::validate_renderbuffer_internal_format(
            GlApi::WebGl1,
            &srgb_ext,
            constants::SRGB_EXT
        ),
        Err(constants::INVALID_ENUM)
    );
    assert!(!format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &srgb_ext,
        constants::SRGB_EXT,
        false
    ));
    assert!(format_validation::is_color_renderable_texture_format(
        GlApi::WebGl1,
        &srgb_ext,
        constants::SRGB_ALPHA_EXT,
        false
    ));

    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB8_ALPHA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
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
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Int(constants::SRGB as i32)
    );

    // Negative controls: SRGB_EXT renderbuffers are invalid and plain RGBA is linear.
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB_EXT, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    let linear = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, linear);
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
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        linear,
        0,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Int(constants::LINEAR as i32)
    );
}

#[test]
fn invalidate_default_framebuffer_accepts_default_attachment_enums() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    for attachment in [constants::COLOR, constants::DEPTH, constants::STENCIL] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[attachment]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.invalidate_sub_framebuffer(constants::FRAMEBUFFER, &[attachment], 0, 0, 2, 2);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
    ctx.invalidate_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR, constants::DEPTH, constants::STENCIL],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Clear bit masks are unknown enums; user attachment points are wrong-target errors.
    for attachment in [
        constants::COLOR_BUFFER_BIT,
        constants::DEPTH_BUFFER_BIT,
        constants::STENCIL_BUFFER_BIT,
    ] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[attachment]);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM, "{attachment:#x}");
    }
    for attachment in [constants::COLOR_ATTACHMENT0, constants::DEPTH_ATTACHMENT] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[attachment]);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_OPERATION,
            "{attachment:#x}"
        );
    }

    // Negative controls: unknown attachment enums and negative regions still error.
    ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[0x9999]);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.invalidate_sub_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR_BUFFER_BIT],
        0,
        0,
        -1,
        2,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn webgl1_half_float_renderbuffers_require_the_extension() {
    let mut ctx = context(GlApi::WebGl1);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    for format in [
        constants::RGB16F,
        constants::RGBA16F,
        constants::R16F,
        constants::RG16F,
        constants::R32F,
        constants::RG32F,
        constants::RGBA32F,
        constants::R11F_G11F_B10F,
        constants::RGBA32I,
    ] {
        ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 2, 2);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_ENUM,
            "format {format:#x} before extension"
        );
    }
    ctx.enable_extension("EXT_color_buffer_half_float");
    for format in [constants::RGB16F, constants::RGBA16F] {
        ctx.renderbuffer_storage(constants::RENDERBUFFER, format, 2, 2);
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
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    }
    // Negative control: sized ES 3.0 float formats stay invalid in WebGL 1.
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA32F, 2, 2);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn recreating_attached_color_attachment_rebuilds_wide_targets() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality::balanced());
    ctx.enable_extension("EXT_color_buffer_float");
    for (internal, format, ty) in [
        (constants::RGBA16F, constants::RGBA, constants::FLOAT),
        (constants::RGBA32F, constants::RGBA, constants::FLOAT),
    ] {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 2, 2, format, ty, None);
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
        let depth = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH24_STENCIL8, 2, 2);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::RENDERBUFFER,
            depth,
        );
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::STENCIL_ATTACHMENT,
            constants::RENDERBUFFER,
            depth,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.bind_texture(constants::TEXTURE_2D, tex);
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
        ctx.viewport(0, 0, 2, 2);
        ctx.clear_color(1.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let mut out = [0u8; 16];
        assert_eq!(
            ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut out),
            16
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);

        // Recreate the attached color texture while the FBO stays bound.
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.delete_texture(tex);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let new_tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, new_tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 2, 2, format, ty, None);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            new_tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        let mut blue = [0u8; 16];
        assert_eq!(
            ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut blue),
            16
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let values: Vec<f32> = blue
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(values, vec![0.0, 0.0, 1.0, 1.0], "format {internal:#x}");

        // Sample the recreated attachment into the default framebuffer.
        ctx.bind_texture(constants::TEXTURE_2D, new_tex);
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
        let sample = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
             uniform sampler2D u_tex;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_tex, v_uv);}",
        );
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.use_program(sample);
        let location = ctx.get_uniform_location(sample, "u_tex");
        ctx.uniform1i(location, 0);
        covering_triangle(&mut ctx);
        ctx.viewport(0, 0, 8, 8);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(center_pixel(&mut ctx), [0, 0, 255, 255]);
    }
}

#[test]
fn shared_float_colorbuffer_hydrates_the_dirty_writer() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality::balanced());
    ctx.enable_extension("EXT_color_buffer_float");
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        2,
        2,
        constants::RGBA,
        constants::FLOAT,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo_a = ctx.create_framebuffer();
    let fbo_b = ctx.create_framebuffer();
    for fbo in [fbo_a, fbo_b] {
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
    }
    ctx.viewport(0, 0, 2, 2);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
    let mut out = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut out),
        16
    );
    let values: Vec<f32> = out
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(values, vec![1.0, 0.0, 0.0, 1.0]);

    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    assert_eq!(
        ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut out),
        16
    );
    let values: Vec<f32> = out
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(values, vec![0.0, 1.0, 0.0, 1.0]);

    // Sampling the shared texture sees the latest writer through the zero-copy path.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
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
    let sample = link(
        &mut ctx,
        ES3_VS_UV,
        "#version 300 es\nprecision highp float;\nin vec2 v_uv;\n\
         uniform sampler2D u_tex;\nout vec4 fragColor;\n\
         void main(){fragColor=texture(u_tex, v_uv);}",
    );
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.use_program(sample);
    let location = ctx.get_uniform_location(sample, "u_tex");
    ctx.uniform1i(location, 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255]);
}

#[test]
fn shared_depth_component32f_texture_hydrates_between_fbos() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality::balanced());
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
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mut fbos = [0u32; 2];
    for fbo in &mut fbos {
        let color = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, color);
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
        let id = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, id);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            color,
            0,
        );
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
        *fbo = id;
    }
    ctx.viewport(0, 0, 2, 2);
    let prog = solid_program(&mut ctx, 0.0, 1.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[1]);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[0]);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.disable(constants::DEPTH_TEST);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // fbo[1] must see the 0.5 depth written by fbo[0], so an equal depth fails LESS.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[1]);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.disable(constants::DEPTH_TEST);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let pixel = ctx.read_pixels(0, 0, 1, 1);
    assert_eq!(pixel, vec![0, 0, 255, 255]);
}

#[test]
fn webgl1_rejects_saturate_destination_blend_factor() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.blend_func(constants::ONE, constants::SRC_ALPHA_SATURATE);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.blend_func_separate(
        constants::ONE,
        constants::SRC_ALPHA_SATURATE,
        constants::ONE,
        constants::ONE,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.blend_func_separate(
        constants::ONE,
        constants::ONE,
        constants::ONE,
        constants::SRC_ALPHA_SATURATE,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    // Negative control: SRC_ALPHA_SATURATE stays a valid WebGL 1 source factor.
    ctx.blend_func(constants::SRC_ALPHA_SATURATE, constants::ZERO);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let mut webgl2 = context(GlApi::WebGl2);
    webgl2.blend_func(constants::ONE, constants::SRC_ALPHA_SATURATE);
    assert_eq!(webgl2.get_error(), constants::NO_ERROR);
}

#[test]
fn read_pixels_integer_respects_pack_layout_and_rejects_bad_requests() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA32I,
        2,
        2,
    );
    ctx.clear_buffer_iv(constants::COLOR, 0, &[-5, 6, 7, 8]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.pixel_storei(constants::PACK_ALIGNMENT, 8);
    ctx.pixel_storei(constants::PACK_ROW_LENGTH, 3);
    ctx.pixel_storei(constants::PACK_SKIP_PIXELS, 1);
    ctx.pixel_storei(constants::PACK_SKIP_ROWS, 1);
    let mut out = [0xAAu8; 160];
    let written = ctx.read_pixels_into(
        0,
        0,
        2,
        2,
        constants::RGBA_INTEGER,
        constants::INT,
        &mut out,
    );
    assert_eq!(written, 144);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(&out[0..16], &[0xAA; 16], "skipped row stays untouched");
    assert_eq!(&out[48..64], &[0xAA; 16], "row padding stays untouched");
    for at in [64usize, 112] {
        let values: Vec<i32> = out[at..at + 32]
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(values, vec![-5, 6, 7, 8, -5, 6, 7, 8]);
    }
    assert_eq!(&out[144..], &[0xAA; 16], "trailing bytes stay untouched");

    // Negative controls: negative sizes and mismatched integer pairs still fail.
    let mut small = [0u8; 4];
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            -1,
            1,
            constants::RGBA_INTEGER,
            constants::INT,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(
        ctx.read_pixels_into(
            0,
            0,
            1,
            1,
            constants::RGBA_INTEGER,
            constants::FLOAT,
            &mut small
        ),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn fresh_depth_renderbuffer_initializes_to_one() {
    let mut ctx = context(GlApi::WebGl1);
    let color = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, color);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA4, 2, 2);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT16, 2, 2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        color,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    let prog = solid_program(&mut ctx, 0.0, 0.0, 1.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 3, 3);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.disable(constants::DEPTH_TEST);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![0, 0, 255, 255]);

    // Negative control: clearing depth to 0 makes the same draw fail the depth test.
    ctx.clear_depth(0.0);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.enable(constants::DEPTH_TEST);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.disable(constants::DEPTH_TEST);
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
}

#[test]
fn renderbuffer_restorage_discards_previous_contents() {
    let mut ctx = context(GlApi::WebGl2);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 2, 2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    ctx.viewport(0, 0, 2, 2);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

    // Re-specifying the attached renderbuffer zeroes it instead of keeping the draw.
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 0]);

    // Multisampled restorage also clears; blit to a resolve buffer to observe it.
    let ms_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, ms_rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 2, constants::RGBA8, 2, 2);
    let ms_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, ms_fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        ms_rb,
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let resolve = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, resolve);
    let resolve_rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, resolve_rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA8, 2, 2);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        resolve_rb,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, ms_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, resolve);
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
    ctx.bind_framebuffer(constants::FRAMEBUFFER, resolve);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);

    ctx.bind_renderbuffer(constants::RENDERBUFFER, ms_rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 2, constants::RGBA8, 2, 2);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, resolve);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, ms_fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, resolve);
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
    ctx.bind_framebuffer(constants::FRAMEBUFFER, resolve);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 0]);
}

#[test]
fn layered_3d_attachment_completeness_and_zero_readback() {
    let mut ctx = context(GlApi::WebGl2);
    let exception = [108u8, 72, 36, 9];
    for target_gl in [constants::TEXTURE_3D, constants::TEXTURE_2D_ARRAY] {
        let tex = ctx.create_texture();
        ctx.bind_texture(target_gl, tex);
        ctx.tex_storage_3d(target_gl, 3, constants::RGBA8, 8, 8, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "target {target_gl}");
        // Write one exception texel into all four layers of level 0.
        let mut data = Vec::new();
        for _ in 0..4 {
            data.extend_from_slice(&exception);
        }
        ctx.tex_sub_image_3d(
            target_gl,
            0,
            0,
            0,
            0,
            1,
            1,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            &data,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "target {target_gl}");
        for level in 0..3u32 {
            let dim = (8u32 >> level).max(1);
            let depth = if target_gl == constants::TEXTURE_3D {
                (4u32 >> level).max(1)
            } else {
                4
            };
            for layer in 0..depth {
                ctx.bind_texture(target_gl, 0);
                let fb = ctx.create_framebuffer();
                ctx.bind_framebuffer(constants::FRAMEBUFFER, fb);
                ctx.framebuffer_texture_layer(
                    constants::FRAMEBUFFER,
                    constants::COLOR_ATTACHMENT0,
                    tex,
                    level as i32,
                    layer as i32,
                );
                assert_eq!(
                    ctx.check_framebuffer_status(constants::FRAMEBUFFER),
                    constants::FRAMEBUFFER_COMPLETE,
                    "target {target_gl} level {level} layer {layer}"
                );
                let pixels = ctx.read_pixels(0, 0, dim as i32, dim as i32);
                let count = (dim * dim * 4) as usize;
                assert_eq!(pixels.len(), count);
                if level == 0 {
                    assert_eq!(&pixels[0..4], &exception, "layer {layer} exception");
                    assert!(
                        pixels[4..].iter().all(|&b| b == 0),
                        "layer {layer} had non-zero pixels"
                    );
                } else {
                    assert!(
                        pixels.iter().all(|&b| b == 0),
                        "level {level} layer {layer} had non-zero pixels"
                    );
                }
            }
        }
    }
    // Integer 3D/array formats read back their exception texels through readPixels.
    for (internal, format, ty, read_ty) in [
        (
            constants::RGBA8UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            constants::UNSIGNED_INT,
        ),
        (
            constants::RGBA8I,
            constants::RGBA_INTEGER,
            constants::BYTE,
            constants::INT,
        ),
    ] {
        for target_gl in [constants::TEXTURE_3D, constants::TEXTURE_2D_ARRAY] {
            let tex = ctx.create_texture();
            ctx.bind_texture(target_gl, tex);
            ctx.tex_image_3d(target_gl, 0, internal, 4, 4, 4, format, ty, None);
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {internal:#x}");
            let mut data = Vec::new();
            for _ in 0..4 {
                data.extend_from_slice(&exception);
            }
            ctx.tex_sub_image_3d(target_gl, 0, 0, 0, 0, 1, 1, 4, format, ty, &data);
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "sub {internal:#x}");
            ctx.bind_texture(target_gl, 0);
            let fb = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fb);
            ctx.framebuffer_texture_layer(
                constants::FRAMEBUFFER,
                constants::COLOR_ATTACHMENT0,
                tex,
                0,
                2,
            );
            assert_eq!(
                ctx.check_framebuffer_status(constants::FRAMEBUFFER),
                constants::FRAMEBUFFER_COMPLETE,
                "integer {internal:#x} target {target_gl}"
            );
            let bytes = ctx.read_pixels_typed(0, 0, 4, 4, format, read_ty);
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "read {internal:#x}");
            assert_eq!(bytes.len(), 4 * 4 * 4 * 4);
            for (channel, value) in exception.iter().enumerate() {
                let at = channel * 4;
                let got =
                    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                assert_eq!(
                    got,
                    u32::from(*value),
                    "integer {internal:#x} channel {channel}"
                );
            }
            assert!(
                bytes[16..].iter().all(|&b| b == 0),
                "integer {internal:#x} target {target_gl} had non-zero pixels"
            );
        }
    }
    // A 1024x1024x8 integer array whose attachment shadow alone overflows the budget
    // stays complete and reads zero texels from its attachment.
    {
        let mut big = make_context(2, 2, GlApi::WebGl2, false, true, 40 * 1024 * 1024);
        let tex = big.create_texture();
        big.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
        big.tex_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            constants::RGBA8UI,
            1024,
            1024,
            8,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            None,
        );
        assert_eq!(big.get_error(), constants::NO_ERROR, "large upload");
        let mut column = Vec::new();
        for _ in 0..8 {
            column.extend_from_slice(&[108u8, 72, 36, 9]);
        }
        big.tex_sub_image_3d(
            constants::TEXTURE_2D_ARRAY,
            0,
            0,
            0,
            0,
            1,
            1,
            8,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            &column,
        );
        assert_eq!(big.get_error(), constants::NO_ERROR, "large sub upload");
        let fb = big.create_framebuffer();
        big.bind_framebuffer(constants::FRAMEBUFFER, fb);
        big.framebuffer_texture_layer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            tex,
            0,
            3,
        );
        assert_eq!(
            big.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE
        );
        assert_eq!(big.get_error(), constants::NO_ERROR, "large attach");
        let bytes =
            big.read_pixels_typed(0, 0, 1, 1, constants::RGBA_INTEGER, constants::UNSIGNED_INT);
        assert_eq!(big.get_error(), constants::NO_ERROR, "large read");
        let channels: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(channels, vec![108, 72, 36, 9]);
    }
    // Mutable 3D texture after the delete/recreate prelude from uninitialized-test-2.
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    let w = 256i32;
    let h = 256i32;
    let d = 8i32;
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        w,
        h,
        d,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let mut bad = vec![0u8; (w * h * d * 4) as usize];
    for (i, b) in bad.iter_mut().enumerate() {
        *b = (i % 255) as u8;
    }
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        w,
        h,
        d,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &bad,
    );
    ctx.delete_texture(tex);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, tex);
    ctx.tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::RGBA8,
        w,
        h,
        d,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let mut column = Vec::new();
    for _ in 0..d {
        column.extend_from_slice(&exception);
    }
    ctx.tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        1,
        1,
        d,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &column,
    );
    for layer in 0..4 {
        ctx.bind_texture(constants::TEXTURE_3D, 0);
        let fb = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fb);
        ctx.framebuffer_texture_layer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            tex,
            0,
            layer,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE,
            "mutable layer {layer}"
        );
        let pixels = ctx.read_pixels(0, 0, 1, 1);
        assert_eq!(&pixels[0..4], &exception, "mutable layer {layer} exception");
        let row = ctx.read_pixels(0, 0, w, 1);
        assert!(
            row[4..].iter().all(|&b| b == 0),
            "mutable layer {layer} row"
        );
    }
}

#[test]
fn invalidate_attachment_enums_match_framebuffer_kind() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.invalidate_framebuffer(
        constants::FRAMEBUFFER,
        &[
            constants::COLOR_ATTACHMENT0,
            constants::DEPTH_ATTACHMENT,
            constants::STENCIL_ATTACHMENT,
            constants::DEPTH_STENCIL_ATTACHMENT,
        ],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for invalid in [
        constants::COLOR,
        constants::DEPTH,
        constants::STENCIL,
        constants::COLOR_ATTACHMENT0 + 4,
    ] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[invalid]);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_OPERATION,
            "fbo {invalid:#x}"
        );
    }
    for invalid in [constants::COLOR_BUFFER_BIT, constants::DEPTH_BUFFER_BIT] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[invalid]);
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM, "fbo {invalid:#x}");
    }
    ctx.invalidate_sub_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR_ATTACHMENT0],
        0,
        0,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.invalidate_sub_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR_ATTACHMENT0],
        0,
        0,
        -1,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
    ctx.invalidate_framebuffer(
        constants::FRAMEBUFFER,
        &[constants::COLOR, constants::DEPTH, constants::STENCIL],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.invalidate_sub_framebuffer(
        constants::READ_FRAMEBUFFER,
        &[constants::DEPTH, constants::STENCIL],
        0,
        0,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for invalid in [
        constants::COLOR_ATTACHMENT0,
        constants::DEPTH_ATTACHMENT,
        constants::STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL_ATTACHMENT,
    ] {
        ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[invalid]);
        assert_eq!(
            ctx.get_error(),
            constants::INVALID_OPERATION,
            "default {invalid:#x}"
        );
    }
    ctx.invalidate_framebuffer(constants::FRAMEBUFFER, &[constants::COLOR_BUFFER_BIT]);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn webgl1_depth_stencil_attachment_point_rules() {
    let mut ctx = context(GlApi::WebGl1);
    for attachment in [constants::DEPTH_ATTACHMENT, constants::STENCIL_ATTACHMENT] {
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        attach_test_renderbuffer(
            &mut ctx,
            constants::COLOR_ATTACHMENT0,
            constants::RGBA4,
            4,
            4,
        );
        attach_test_renderbuffer(&mut ctx, attachment, constants::DEPTH_STENCIL, 4, 4);
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            "combined rbo at {attachment:#x}"
        );
    }
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA4,
        4,
        4,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    // A conflicting separate point is FRAMEBUFFER_UNSUPPORTED, and detaching it restores the
    // combined attachment.
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_UNSUPPORTED
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    // Depth attached first, then a conflicting combined point; detaching the combined point
    // restores the depth attachment.
    let other = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, other);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA4,
        4,
        4,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
        4,
        4,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_UNSUPPORTED
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    // Combined depth-stencil texture only attaches at DEPTH_STENCIL_ATTACHMENT in WebGL 1.
    ctx.enable_extension("WEBGL_depth_texture");
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_STENCIL,
        4,
        4,
        constants::DEPTH_STENCIL,
        constants::UNSIGNED_INT_24_8,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    for attachment in [constants::DEPTH_ATTACHMENT, constants::STENCIL_ATTACHMENT] {
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            attachment,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT,
            "combined texture at {attachment:#x}"
        );
    }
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

    // Deleting the conflicting separate depth attachment restores the combined point.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut ctx,
        constants::COLOR_ATTACHMENT0,
        constants::RGBA4,
        4,
        4,
    );
    attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL,
        4,
        4,
    );
    let conflicting = attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
        4,
        4,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_UNSUPPORTED
    );
    ctx.delete_renderbuffer(conflicting);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    // Negative control: WebGL 2 lets a combined renderbuffer back DEPTH_ATTACHMENT alone.
    let mut webgl2 = context(GlApi::WebGl2);
    let fbo = webgl2.create_framebuffer();
    webgl2.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    attach_test_renderbuffer(
        &mut webgl2,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_STENCIL,
        4,
        4,
    );
    assert_eq!(
        webgl2.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
}

#[test]
fn depth_stencil_attachment_queries_require_matching_points() {
    let mut ctx = context(GlApi::WebGl2);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let depth = attach_test_renderbuffer(
        &mut ctx,
        constants::DEPTH_ATTACHMENT,
        constants::DEPTH_COMPONENT16,
        4,
        4,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let stencil = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, stencil);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::STENCIL_INDEX8, 4, 4);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        stencil,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(depth as i32)
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(stencil as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::DEPTH_STENCIL_ATTACHMENT,
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
        ),
        ParameterValue::Int(0)
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let combined = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, combined);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_STENCIL, 4, 4);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        combined,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    for attachment in [
        constants::DEPTH_ATTACHMENT,
        constants::STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL_ATTACHMENT,
    ] {
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                attachment,
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
            ),
            ParameterValue::Int(combined as i32),
            "attachment {attachment:#x}"
        );
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        0,
    );
    for attachment in [
        constants::DEPTH_ATTACHMENT,
        constants::STENCIL_ATTACHMENT,
        constants::DEPTH_STENCIL_ATTACHMENT,
    ] {
        assert_eq!(
            ctx.get_framebuffer_attachment_parameter(
                constants::FRAMEBUFFER,
                attachment,
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME
            ),
            ParameterValue::Int(0)
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
}

#[test]
fn framebuffer_component_type_reports_each_internal_format() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_render_snorm");
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    const SIGNED_NORMALIZED: u32 = 0x8F9C;
    use constants::*;
    let cases = [
        (R8, UNSIGNED_NORMALIZED),
        (RG8, UNSIGNED_NORMALIZED),
        (RGB8, UNSIGNED_NORMALIZED),
        (RGB565, UNSIGNED_NORMALIZED),
        (RGBA4, UNSIGNED_NORMALIZED),
        (RGB5_A1, UNSIGNED_NORMALIZED),
        (RGBA8, UNSIGNED_NORMALIZED),
        (RGB10_A2, UNSIGNED_NORMALIZED),
        (RGB10_A2UI, UNSIGNED_INT),
        (SRGB8_ALPHA8, UNSIGNED_NORMALIZED),
        (R8I, INT),
        (R8UI, UNSIGNED_INT),
        (R16I, INT),
        (R16UI, UNSIGNED_INT),
        (R32I, INT),
        (R32UI, UNSIGNED_INT),
        (RG8I, INT),
        (RG8UI, UNSIGNED_INT),
        (RG16I, INT),
        (RG16UI, UNSIGNED_INT),
        (RG32I, INT),
        (RG32UI, UNSIGNED_INT),
        (RGBA8I, INT),
        (RGBA8UI, UNSIGNED_INT),
        (RGBA16I, INT),
        (RGBA16UI, UNSIGNED_INT),
        (RGBA32I, INT),
        (RGBA32UI, UNSIGNED_INT),
        (R8_SNORM, SIGNED_NORMALIZED),
        (RG8_SNORM, SIGNED_NORMALIZED),
        (RGBA8_SNORM, SIGNED_NORMALIZED),
    ];
    for (internal, expected) in cases {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_storage_2d(constants::TEXTURE_2D, 1, internal, 4, 4);
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "storage {internal:#x}"
        );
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
                constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
            ),
            ParameterValue::Int(expected as i32),
            "component type {internal:#x}"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "query {internal:#x}");
    }
}

#[test]
fn webgl1_float_renderbuffers_and_attachment_queries() {
    let mut ctx = context(GlApi::WebGl1);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        0,
    );
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGB565, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Unsupported
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    ctx.enable_extension("OES_texture_float");
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_extension("WEBGL_color_buffer_float");
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGB565, 8, 8);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::RGBA32F, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
        ),
        ParameterValue::Int(constants::FLOAT as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Combined depth-stencil attachments refuse the single component type query.
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        0,
    );
    let ds = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, ds);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_STENCIL, 8, 8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_STENCIL_ATTACHMENT,
        constants::RENDERBUFFER,
        ds,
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

    ctx.enable_extension("EXT_sRGB");
    let srgb = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, srgb);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB_ALPHA_EXT,
        4,
        4,
        constants::SRGB_ALPHA_EXT,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo2 = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo2);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        srgb,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Int(constants::SRGB as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    let rgb_srgb = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, rgb_srgb);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB_EXT,
        4,
        4,
        constants::SRGB_EXT,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        rgb_srgb,
        0,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_framebuffer_attachment_parameter(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
        ),
        ParameterValue::Int(constants::SRGB as i32)
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );
}

#[test]
fn sample_buffers_reports_the_bound_draw_framebuffer_samples() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_BUFFERS),
        ParameterValue::Int(0)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLES),
        ParameterValue::Int(0)
    );
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage_multisample(constants::RENDERBUFFER, 4, constants::RGBA8, 4, 4);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::RENDERBUFFER,
        rb,
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_BUFFERS),
        ParameterValue::Int(1)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLES),
        ParameterValue::Int(4)
    );
    // Negative control: reading from the single-sample default framebuffer reports zero.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert_eq!(
        ctx.get_parameter(constants::SAMPLE_BUFFERS),
        ParameterValue::Int(0)
    );
    assert_eq!(
        ctx.get_parameter(constants::SAMPLES),
        ParameterValue::Int(0)
    );
}

#[test]
fn webgl1_srgb_framebuffer_draws_without_error() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("EXT_sRGB");
    let prog = solid_program(&mut ctx, 0.5, 0.5, 0.5, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::SRGB_ALPHA_EXT,
        4,
        4,
        constants::SRGB_ALPHA_EXT,
        constants::UNSIGNED_BYTE,
        None,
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
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "draw to srgb texture");

    let rb = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::SRGB8_ALPHA8, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let fbo2 = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo2);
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
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "draw to srgb rbo");
}

#[test]
fn shared_colorbuffer_blends_narrow_formats_consistently() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality::balanced());
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.enable_extension("EXT_float_blend");
    ctx.viewport(0, 0, 4, 4);
    let cases = [
        (
            constants::RG8,
            constants::RG,
            constants::UNSIGNED_BYTE,
            true,
        ),
        (constants::R16F, constants::RED, constants::FLOAT, false),
        (constants::RG16F, constants::RG, constants::FLOAT, false),
        (constants::RGBA16F, constants::RGBA, constants::FLOAT, false),
        (
            constants::R11F_G11F_B10F,
            constants::RGB,
            constants::FLOAT,
            false,
        ),
    ];
    for (internal, format, ty, normalized) in cases {
        let tex = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 4, 4, format, ty, None);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "{internal:#x}");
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
        let a = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, a);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );
        assert_eq!(
            ctx.check_framebuffer_status(constants::FRAMEBUFFER),
            constants::FRAMEBUFFER_COMPLETE,
            "{internal:#x}"
        );
        let b = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, b);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            tex,
            0,
        );

        let base = solid_program(&mut ctx, 0.25, 0.5, 0.75, 1.0);
        ctx.use_program(base);
        covering_triangle(&mut ctx);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, a);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.enable(constants::DEPTH_TEST);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.disable(constants::DEPTH_TEST);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "draw A {internal:#x}");

        let blend = solid_program(&mut ctx, 0.5, 0.0, 0.0, 0.5);
        ctx.use_program(blend);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, b);
        ctx.enable(constants::BLEND);
        ctx.blend_func_separate(
            constants::SRC_ALPHA,
            constants::ONE_MINUS_SRC_ALPHA,
            constants::ZERO,
            constants::ONE,
        );
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.disable(constants::BLEND);
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "blend B {internal:#x}"
        );

        let expected: [f32; 4] = match internal {
            constants::RG8 => [0.375, 0.25, 0.0, 1.0],
            constants::R16F => [0.375, 0.0, 0.0, 1.0],
            constants::RG16F => [0.375, 0.25, 0.0, 1.0],
            _ => [0.375, 0.25, 0.375, 1.0],
        };
        if normalized {
            let got = ctx.read_pixels(0, 0, 1, 1);
            for (channel, want) in expected.iter().enumerate() {
                let want = (want * 255.0).round() as u8;
                assert!(
                    got[channel].abs_diff(want) <= 2,
                    "{internal:#x} channel {channel}: {got:?} vs {expected:?}"
                );
            }
        } else {
            let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
            assert_eq!(bytes.len(), 16);
            for (channel, want) in expected.iter().enumerate() {
                let at = channel * 4;
                let got =
                    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                assert!(
                    (got - want).abs() <= 0.02,
                    "{internal:#x} channel {channel}: {got} vs {want}"
                );
            }
        }
        // The shared texture samples the same values after syncing the dirty plane.
        let sample = link(
            &mut ctx,
            ES3_VS_UV,
            "#version 300 es\nprecision highp float;\nuniform sampler2D u_tex;\n\
             in vec2 v_uv;\nout vec4 color;\nvoid main(){color=texture(u_tex,v_uv);}",
        );
        ctx.use_program(sample);
        ctx.uniform1i(ctx.get_uniform_location(sample, "u_tex"), 0);
        covering_triangle(&mut ctx);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "sample {internal:#x}");
        let got = ctx.read_pixels(2, 2, 1, 1);
        for (channel, want) in expected.iter().enumerate() {
            let want = (want * 255.0).round() as u8;
            assert!(
                got[channel].abs_diff(want) <= 4,
                "sampled {internal:#x} channel {channel}: {got:?} vs {expected:?}"
            );
        }
    }
}

#[test]
fn shared_colorbuffer_renderbuffer_blends_narrow_formats_consistently() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_quality(GlQuality::balanced());
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.enable_extension("EXT_float_blend");
    ctx.viewport(0, 0, 4, 4);
    for internal in [
        constants::RG8,
        constants::R16F,
        constants::RG16F,
        constants::RGBA16F,
        constants::R11F_G11F_B10F,
    ] {
        let rb = ctx.create_renderbuffer();
        ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
        ctx.renderbuffer_storage(constants::RENDERBUFFER, internal, 4, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "{internal:#x}");
        let a = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, a);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        let b = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, b);
        ctx.framebuffer_renderbuffer(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::RENDERBUFFER,
            rb,
        );
        let base = solid_program(&mut ctx, 0.25, 0.5, 0.75, 1.0);
        ctx.use_program(base);
        covering_triangle(&mut ctx);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, a);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let blend = solid_program(&mut ctx, 0.5, 0.0, 0.0, 0.5);
        ctx.use_program(blend);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, b);
        ctx.enable(constants::BLEND);
        ctx.blend_func_separate(
            constants::SRC_ALPHA,
            constants::ONE_MINUS_SRC_ALPHA,
            constants::ZERO,
            constants::ONE,
        );
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        ctx.disable(constants::BLEND);
        let expected: [f32; 4] = match internal {
            constants::RG8 => [0.375, 0.25, 0.0, 1.0],
            constants::R16F => [0.375, 0.0, 0.0, 1.0],
            constants::RG16F => [0.375, 0.25, 0.0, 1.0],
            _ => [0.375, 0.25, 0.375, 1.0],
        };
        let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
        for (channel, want) in expected.iter().enumerate() {
            let at = channel * 4;
            let got = f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
            assert!(
                (got - want).abs() <= 0.02,
                "rbo {internal:#x} channel {channel}: {got} vs {want}"
            );
        }
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "rbo {internal:#x}");
    }
}

#[test]
fn recreating_color_attachment_keeps_wide_integer_targets_working() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_color_buffer_float");
    for (internal, format, ty) in [
        (constants::RGBA32F, constants::RGBA, constants::FLOAT),
        (
            constants::RGBA8UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (constants::RG16I, constants::RG_INTEGER, constants::SHORT),
        (
            constants::R32UI,
            constants::RED_INTEGER,
            constants::UNSIGNED_INT,
        ),
    ] {
        for texture_backed in [true, false] {
            let fbo = ctx.create_framebuffer();
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
            let make_color = |ctx: &mut GlContext| -> u32 {
                if texture_backed {
                    let tex = ctx.create_texture();
                    ctx.bind_texture(constants::TEXTURE_2D, tex);
                    ctx.tex_image_2d(constants::TEXTURE_2D, 0, internal, 4, 4, format, ty, None);
                    assert_eq!(ctx.get_error(), constants::NO_ERROR, "tex {internal:#x}");
                    tex
                } else {
                    let rb = ctx.create_renderbuffer();
                    ctx.bind_renderbuffer(constants::RENDERBUFFER, rb);
                    ctx.renderbuffer_storage(constants::RENDERBUFFER, internal, 4, 4);
                    assert_eq!(ctx.get_error(), constants::NO_ERROR, "rbo {internal:#x}");
                    rb
                }
            };
            let attach_color = |ctx: &mut GlContext, id: u32| {
                if texture_backed {
                    ctx.framebuffer_texture_2d(
                        constants::FRAMEBUFFER,
                        constants::COLOR_ATTACHMENT0,
                        constants::TEXTURE_2D,
                        id,
                        0,
                    );
                } else {
                    ctx.framebuffer_renderbuffer(
                        constants::FRAMEBUFFER,
                        constants::COLOR_ATTACHMENT0,
                        constants::RENDERBUFFER,
                        id,
                    );
                }
            };
            let color = make_color(&mut ctx);
            attach_color(&mut ctx, color);
            let ds = ctx.create_renderbuffer();
            ctx.bind_renderbuffer(constants::RENDERBUFFER, ds);
            ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH24_STENCIL8, 4, 4);
            ctx.framebuffer_renderbuffer(
                constants::FRAMEBUFFER,
                constants::DEPTH_ATTACHMENT,
                constants::RENDERBUFFER,
                ds,
            );
            ctx.framebuffer_renderbuffer(
                constants::FRAMEBUFFER,
                constants::STENCIL_ATTACHMENT,
                constants::RENDERBUFFER,
                ds,
            );
            assert_eq!(
                ctx.check_framebuffer_status(constants::FRAMEBUFFER),
                constants::FRAMEBUFFER_COMPLETE,
                "{internal:#x} texture {texture_backed}"
            );
            ctx.clear_depth(0.25);
            ctx.clear_stencil(7);
            ctx.clear(constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT);
            assert_eq!(ctx.get_error(), constants::NO_ERROR);
            if texture_backed {
                ctx.delete_texture(color);
            } else {
                ctx.delete_renderbuffer(color);
            }
            let color = make_color(&mut ctx);
            attach_color(&mut ctx, color);
            assert_eq!(
                ctx.check_framebuffer_status(constants::FRAMEBUFFER),
                constants::FRAMEBUFFER_COMPLETE,
                "recreated {internal:#x} texture {texture_backed}"
            );
            let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
            assert!(
                close(target.depth.as_ref().expect("depth")[0], 0.25),
                "recreated {internal:#x} texture {texture_backed} lost depth"
            );
            assert_eq!(
                target.stencil.as_ref().expect("stencil")[0],
                7,
                "recreated {internal:#x} texture {texture_backed} lost stencil"
            );
            if internal == constants::RGBA32F {
                ctx.clear_color(0.25, 0.5, 0.75, 1.0);
                ctx.clear(constants::COLOR_BUFFER_BIT);
            } else if internal == constants::RGBA8UI {
                ctx.clear_buffer_uiv(constants::COLOR, 0, &[1, 2, 3, 4]);
            } else if internal == constants::RG16I {
                ctx.clear_buffer_iv(constants::COLOR, 0, &[-5, 6, 0, 0]);
            } else {
                ctx.clear_buffer_uiv(constants::COLOR, 0, &[7, 0, 0, 0]);
            }
            assert_eq!(
                ctx.get_error(),
                constants::NO_ERROR,
                "clear {internal:#x} texture {texture_backed}"
            );
            ctx.clear(constants::DEPTH_BUFFER_BIT | constants::STENCIL_BUFFER_BIT);
            if internal == constants::RGBA32F {
                let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
                let r = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                assert!((r - 0.25).abs() < 0.01, "{r}");
            } else if internal == constants::RGBA8UI {
                let bytes = ctx.read_pixels_typed(
                    0,
                    0,
                    1,
                    1,
                    constants::RGBA_INTEGER,
                    constants::UNSIGNED_INT,
                );
                let red = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                assert_eq!(red, 1, "RGBA8UI red");
            } else if internal == constants::RG16I {
                let bytes =
                    ctx.read_pixels_typed(0, 0, 1, 1, constants::RG_INTEGER, constants::INT);
                let red = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                assert_eq!(red, -5, "RG16I red");
            } else {
                let bytes = ctx.read_pixels_typed(
                    0,
                    0,
                    1,
                    1,
                    constants::RED_INTEGER,
                    constants::UNSIGNED_INT,
                );
                let red = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                assert_eq!(red, 7, "R32UI red");
            }
            assert_eq!(
                ctx.get_error(),
                constants::NO_ERROR,
                "read {internal:#x} texture {texture_backed}"
            );
            ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
            if texture_backed {
                ctx.delete_texture(color);
            } else {
                ctx.delete_renderbuffer(color);
            }
            ctx.delete_renderbuffer(ds);
            ctx.delete_framebuffer(fbo);
        }
    }
}

#[test]
fn drawing_buffer_storage_srgb8_alpha8_encodes_clear_color() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_drawing_buffer_storage(constants::SRGB8_ALPHA8, 16, 32)
        .expect("sized sRGB drawing buffer");
    ctx.clear_color(0.21586, 0.05127, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let px = ctx.read_pixels(0, 0, 1, 1);
    assert_eq!(px, vec![128, 64, 0, 255]);
    let rgba8 = ctx.framebuffer_rgba8();
    assert_eq!(rgba8.len(), 16 * 32 * 4);
    assert_eq!(&rgba8[0..4], &[128, 64, 0, 255]);
}

#[test]
fn drawing_buffer_storage_rgba16f_reads_floats_and_quantizes_rgba8() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.set_drawing_buffer_storage(constants::RGBA16F, 18, 28)
        .expect("sized float drawing buffer");
    assert_eq!(ctx.dimensions(), (18, 28));
    ctx.clear_color(0.25, 0.5, 0.75, 0.125);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
    assert_eq!(bytes.len(), 16);
    let floats: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    assert_eq!(floats, vec![0.25, 0.5, 0.75, 0.125]);
    let rgba8 = ctx.copy_framebuffer_rgba8().expect("quantized copy");
    assert_eq!(rgba8.len(), 18 * 28 * 4);
    assert_eq!(&rgba8[0..4], &[64, 128, 191, 32]);
}

#[test]
fn default_rgba8_drawing_buffer_rejects_float_read_pixels() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let mut out = [0u8; 16];
    assert_eq!(
        ctx.read_pixels_into(0, 0, 1, 1, constants::RGBA, constants::FLOAT, &mut out),
        0
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(
        ctx.get_parameter(constants::IMPLEMENTATION_COLOR_READ_TYPE),
        ParameterValue::Int(constants::UNSIGNED_BYTE as i32)
    );
}
