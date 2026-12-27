// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-copy FBO/texture float sync, copy-on-write safety, and balanced/exact parity.

use super::*;
use crate::texture::TexelData;
use std::rc::Rc;

const W: u32 = 8;
const H: u32 = 8;

fn quality_context(quality: GlQuality) -> GlContext {
    let mut ctx = GlContext::new(ContextConfig {
        width: W,
        height: H,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    enable_test_extensions(&mut ctx);
    ctx.set_quality(quality);
    ctx.viewport(0, 0, W as i32, H as i32);
    ctx
}

fn bind_fullscreen_quad(ctx: &mut GlContext) {
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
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
}

fn solid_program(ctx: &mut GlContext) -> u32 {
    link(
        ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
    )
}

fn sample_program(ctx: &mut GlContext) -> u32 {
    link(
        ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
    )
}

fn draw_solid(ctx: &mut GlContext, program: u32, color: [f32; 4]) {
    ctx.use_program(program);
    let location = ctx.get_uniform_location(program, "u_color");
    ctx.uniform4f(location, color[0], color[1], color[2], color[3]);
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
}

fn draw_sampling(ctx: &mut GlContext, program: u32, texture: u32) {
    ctx.use_program(program);
    let location = ctx.get_uniform_location(program, "u_tex");
    ctx.uniform1i(location, 0);
    ctx.active_texture(constants::TEXTURE0);
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
}

fn float_texture(ctx: &mut GlContext, internal: u32) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        internal,
        W as i32,
        H as i32,
        constants::RGBA,
        if internal == constants::RGBA16F {
            constants::HALF_FLOAT
        } else {
            constants::FLOAT
        },
        None,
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
    tex
}

fn float_fbo(ctx: &mut GlContext, texture: u32) -> u32 {
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    fbo
}

fn fbo_plane_rc(ctx: &GlContext, fbo: u32) -> &Rc<Vec<f32>> {
    let fbo = ctx.framebuffers.get(&fbo).expect("fbo");
    match fbo.target.colors[0].as_ref().expect("color plane") {
        ColorPlane::Rgba32F(rc) => rc,
        other => panic!("expected Rgba32F plane, got {other:?}"),
    }
}

fn fbo_f16_rc(ctx: &GlContext, fbo: u32) -> &Rc<Vec<u16>> {
    let fbo = ctx.framebuffers.get(&fbo).expect("fbo");
    match fbo.target.colors[0].as_ref().expect("color plane") {
        ColorPlane::Rgba16F(rc) => rc,
        other => panic!("expected Rgba16F plane, got {other:?}"),
    }
}

fn tex_level_rc(ctx: &GlContext, texture: u32) -> &Rc<Vec<f32>> {
    let level = ctx
        .textures
        .get(&texture)
        .expect("texture")
        .test_level(0, 0)
        .expect("level 0");
    match &level.data {
        TexelData::F32(rc) => rc,
        other => panic!("expected F32 level storage, got {other:?}"),
    }
}

fn tex_f16_rc(ctx: &GlContext, texture: u32) -> &Rc<Vec<u16>> {
    let level = ctx
        .textures
        .get(&texture)
        .expect("texture")
        .test_level(0, 0)
        .expect("level 0");
    match &level.data {
        TexelData::F16(rc) => rc,
        other => panic!("expected F16 level storage, got {other:?}"),
    }
}

fn fbo_f16_ptr(ctx: &GlContext, fbo: u32) -> usize {
    fbo_f16_rc(ctx, fbo).as_slice().as_ptr() as usize
}

fn tex_f16_ptr(ctx: &GlContext, texture: u32) -> usize {
    tex_f16_rc(ctx, texture).as_slice().as_ptr() as usize
}

fn plane_bits(ctx: &GlContext, fbo: u32) -> Vec<u32> {
    let plane = ctx.framebuffers.get(&fbo).expect("fbo").target.colors[0]
        .as_ref()
        .expect("color plane");
    (0..(W * H) as usize)
        .flat_map(|idx| plane.read_rgba(idx).map(f32::to_bits))
        .collect()
}

fn fbo_data_ptr(ctx: &GlContext, fbo: u32) -> usize {
    fbo_plane_rc(ctx, fbo).as_slice().as_ptr() as usize
}

#[allow(dead_code)]
fn tex_data_ptr(ctx: &GlContext, texture: u32) -> usize {
    tex_level_rc(ctx, texture).as_slice().as_ptr() as usize
}

/// Pairs two Rgba16F FBOs in a ping-pong loop; after frame 1 the shared `Rc` payloads keep
/// the same backing `Vec<f32>` address across frames with bit-exact balanced/exact parity.
#[test]
fn balanced_pingpong_fbo_texture_sync_reuses_backing_vec() {
    let color_a = [0.25f32, 0.5, 0.75, 1.0];
    let color_b = [0.125f32, 0.375, 0.625, 0.875];

    let mut balanced = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut balanced);
    let sample = sample_program(&mut balanced);
    let tex_a = float_texture(&mut balanced, constants::RGBA16F);
    let tex_b = float_texture(&mut balanced, constants::RGBA16F);
    let fbo_a = float_fbo(&mut balanced, tex_a);
    let fbo_b = float_fbo(&mut balanced, tex_b);
    balanced.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    balanced.clear_color(color_a[0], color_a[1], color_a[2], color_a[3]);
    balanced.clear(constants::COLOR_BUFFER_BIT);
    balanced.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
    balanced.clear_color(color_b[0], color_b[1], color_b[2], color_b[3]);
    balanced.clear(constants::COLOR_BUFFER_BIT);

    let mut first_ptrs: Option<(usize, usize)> = None;
    for frame in 0..3 {
        balanced.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
        draw_sampling(&mut balanced, sample, tex_a);
        balanced.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
        draw_sampling(&mut balanced, sample, tex_b);
        balanced.bind_framebuffer(constants::FRAMEBUFFER, 0);
        balanced.sync_framebuffer(fbo_a);
        balanced.sync_framebuffer(fbo_b);
        let plane_a = fbo_f16_rc(&balanced, fbo_a);
        let level_a = tex_f16_rc(&balanced, tex_a);
        let plane_b = fbo_f16_rc(&balanced, fbo_b);
        let level_b = tex_f16_rc(&balanced, tex_b);
        assert!(Rc::ptr_eq(plane_a, level_a), "frame {frame}: A not shared");
        assert!(Rc::ptr_eq(plane_b, level_b), "frame {frame}: B not shared");
        assert_eq!(Rc::strong_count(plane_a), 2, "frame {frame}: A owners");
        assert_eq!(Rc::strong_count(plane_b), 2, "frame {frame}: B owners");
        let level = balanced
            .textures
            .get(&tex_a)
            .expect("tex A")
            .test_level(0, 0)
            .expect("level 0");
        assert_eq!(level.format, TexFormat::Rgba16F);
        assert!(level.y_flipped(), "balanced sync keeps top-down storage");
        let ptrs = (fbo_f16_ptr(&balanced, fbo_a), fbo_f16_ptr(&balanced, fbo_b));
        assert_eq!(ptrs.0, tex_f16_ptr(&balanced, tex_a));
        assert_eq!(ptrs.1, tex_f16_ptr(&balanced, tex_b));
        match first_ptrs {
            None => first_ptrs = Some(ptrs),
            Some(expected) => assert_eq!(ptrs, expected, "frame {frame}: backing Vec moved"),
        }
    }
    let balanced_bits_a = plane_bits(&balanced, fbo_a);
    let balanced_bits_b = plane_bits(&balanced, fbo_b);
    assert!(balanced_bits_a
        .iter()
        .any(|&bits| bits != balanced_bits_a[0]));
    assert_eq!(balanced_bits_a, balanced_bits_b);

    // Exact mode takes the F16 encode path; the same ping-pong still matches bit for bit
    // because every channel value is exactly representable in binary16.
    let mut exact = quality_context(GlQuality::exact());
    bind_fullscreen_quad(&mut exact);
    let exact_sample = sample_program(&mut exact);
    let exact_tex_a = float_texture(&mut exact, constants::RGBA16F);
    let exact_tex_b = float_texture(&mut exact, constants::RGBA16F);
    let exact_fbo_a = float_fbo(&mut exact, exact_tex_a);
    let exact_fbo_b = float_fbo(&mut exact, exact_tex_b);
    exact.bind_framebuffer(constants::FRAMEBUFFER, exact_fbo_a);
    exact.clear_color(color_a[0], color_a[1], color_a[2], color_a[3]);
    exact.clear(constants::COLOR_BUFFER_BIT);
    exact.bind_framebuffer(constants::FRAMEBUFFER, exact_fbo_b);
    exact.clear_color(color_b[0], color_b[1], color_b[2], color_b[3]);
    exact.clear(constants::COLOR_BUFFER_BIT);
    for _ in 0..3 {
        exact.bind_framebuffer(constants::FRAMEBUFFER, exact_fbo_b);
        draw_sampling(&mut exact, exact_sample, exact_tex_a);
        exact.bind_framebuffer(constants::FRAMEBUFFER, exact_fbo_a);
        draw_sampling(&mut exact, exact_sample, exact_tex_b);
        exact.bind_framebuffer(constants::FRAMEBUFFER, 0);
        exact.sync_framebuffer(exact_fbo_a);
        exact.sync_framebuffer(exact_fbo_b);
    }
    assert_eq!(plane_bits(&exact, exact_fbo_a), balanced_bits_a);
    assert_eq!(plane_bits(&exact, exact_fbo_b), balanced_bits_b);
    assert_eq!(balanced.get_error(), constants::NO_ERROR);
    assert_eq!(exact.get_error(), constants::NO_ERROR);
}

/// A scissored additive draw into a shared FBO mutates the plane in place: pixels outside
/// the scissor keep their value and the texture sees the blended corner after re-sync.
#[test]
fn balanced_scissored_additive_update_preserves_shared_plane() {
    let base = [0.25f32, 0.5, 0.75, 1.0];
    let delta = [0.5f32, 0.25, 0.0, 0.0];
    let blended = [0.75f32, 0.75, 0.75, 1.0];
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let sample = sample_program(&mut ctx);
    let tex = float_texture(&mut ctx, constants::RGBA16F);
    let fbo = float_fbo(&mut ctx, tex);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, base);
    // Sampling Texture A syncs the dirty FBO plane into the texture, sharing its Rc.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sampling(&mut ctx, sample, tex);
    assert!(Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, tex)));
    let plane_ptr = fbo_f16_ptr(&ctx, fbo);
    let tex_ptr = tex_f16_ptr(&ctx, tex);
    assert_eq!(plane_ptr, tex_ptr);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.enable(constants::SCISSOR_TEST);
    ctx.scissor(4, 4, 4, 4);
    ctx.enable(constants::BLEND);
    ctx.blend_func(constants::ONE, constants::ONE);
    draw_solid(&mut ctx, solid, delta);
    ctx.disable(constants::BLEND);
    ctx.disable(constants::SCISSOR_TEST);
    assert_eq!(
        fbo_f16_ptr(&ctx, fbo),
        plane_ptr,
        "partial update copied the shared plane"
    );
    assert_eq!(
        tex_f16_rc(&ctx, tex).len(),
        0,
        "stale texture ref was not released"
    );

    // Sampling Texture A again re-syncs the FBO and restores the shared payload.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sampling(&mut ctx, sample, tex);
    ctx.sync_framebuffer(fbo);
    assert!(Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, tex)));
    assert_eq!(fbo_f16_ptr(&ctx, fbo), plane_ptr);
    assert_eq!(tex_f16_ptr(&ctx, tex), tex_ptr);

    let mut texture_plane = vec![0.0f32; (W * H * 4) as usize];
    assert!(ctx
        .textures
        .get(&tex)
        .expect("texture")
        .copy_level_rgba32f_flipped(0, 0, &mut texture_plane));
    for row in 0..H as usize {
        for col in 0..W as usize {
            let inside = (4..8).contains(&col) && row < 4;
            let expected = if inside { blended } else { base };
            let at = (row * W as usize + col) * 4;
            for (channel, want) in expected.iter().enumerate() {
                assert_eq!(
                    texture_plane[at + channel].to_bits(),
                    want.to_bits(),
                    "texture ({col},{row}) channel {channel}"
                );
            }
        }
    }

    // The sampled default-framebuffer readback matches the same regions in GL coordinates.
    let inside = ctx.read_pixels(4, 4, 1, 1);
    assert_eq!(inside, vec![191, 191, 191, 255]);
    let outside = ctx.read_pixels(0, 4, 1, 1);
    assert_eq!(outside, vec![64, 128, 191, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Clearing a shared FBO releases the stale texture reference; detaching the texture then
/// syncs the cleared plane back so sampling the detached texture sees the new pixels.
#[test]
fn balanced_detach_after_shared_write_sees_latest_pixels() {
    let first = [0.25f32, 0.5, 0.75, 1.0];
    let cleared = [0.5f32, 0.25, 0.75, 1.0];
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let sample = sample_program(&mut ctx);
    let tex = float_texture(&mut ctx, constants::RGBA16F);
    let fbo = float_fbo(&mut ctx, tex);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, first);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sampling(&mut ctx, sample, tex);
    assert!(Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, tex)));
    let plane_ptr = fbo_f16_ptr(&ctx, fbo);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.clear_color(cleared[0], cleared[1], cleared[2], cleared[3]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(fbo_f16_ptr(&ctx, fbo), plane_ptr);
    assert_eq!(
        tex_f16_rc(&ctx, tex).len(),
        0,
        "clear did not release the texture ref"
    );

    // Detaching syncs the dirty FBO back into the texture before removing the attachment.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        0,
        0,
    );
    assert_eq!(tex_f16_ptr(&ctx, tex), plane_ptr);
    let mut texture_plane = vec![0.0f32; (W * H * 4) as usize];
    assert!(ctx
        .textures
        .get(&tex)
        .expect("texture")
        .copy_level_rgba32f_flipped(0, 0, &mut texture_plane));
    for pixel in texture_plane.chunks_exact(4) {
        for (channel, want) in cleared.iter().enumerate() {
            assert_eq!(pixel[channel].to_bits(), want.to_bits());
        }
    }

    // Sampling the detached texture after the write still yields the cleared pixels.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sampling(&mut ctx, sample, tex);
    let pixels = ctx.read_pixels(0, 0, W as i32, H as i32);
    for pixel in pixels.chunks_exact(4) {
        assert_eq!(pixel, [128, 64, 191, 255]);
    }
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `generateMipmap` clones a shared float level before reversing rows, so the FBO plane
/// keeps its original top-down pixels while the texture gains a GL-oriented mip chain.
#[test]
fn balanced_generate_mipmap_cow_keeps_fbo_plane_intact() {
    let color = [0.25f32, 0.5, 0.75, 1.0];
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let sample = sample_program(&mut ctx);
    let tex = float_texture(&mut ctx, constants::RGBA32F);
    let fbo = float_fbo(&mut ctx, tex);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, color);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sampling(&mut ctx, sample, tex);
    assert!(Rc::ptr_eq(fbo_plane_rc(&ctx, fbo), tex_level_rc(&ctx, tex)));
    let plane_ptr = fbo_data_ptr(&ctx, fbo);
    let before = plane_bits(&ctx, fbo);

    ctx.active_texture(constants::TEXTURE0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.enable_extension("OES_texture_float_linear");
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    assert_eq!(
        plane_bits(&ctx, fbo),
        before,
        "FBO plane was corrupted by CoW"
    );
    assert_eq!(fbo_data_ptr(&ctx, fbo), plane_ptr);
    let texture = ctx.textures.get(&tex).expect("texture");
    let level0 = texture.test_level(0, 0).expect("level 0");
    assert!(!level0.y_flipped(), "mipmap generation normalizes level 0");
    assert!(
        !Rc::ptr_eq(fbo_plane_rc(&ctx, fbo), tex_level_rc(&ctx, tex)),
        "CoW must give the texture its own allocation"
    );
    assert!(
        texture.test_level(0, 1).is_some(),
        "mip level 1 was generated"
    );
}

/// Hydrating an FBO from a `y_flipped` `F16` texture level shares the same `Rc` in O(1).
#[test]
fn balanced_fbo_hydration_shares_flipped_f16_texture() {
    let color = [0.25f32, 0.5, 0.75, 1.0];
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let tex = float_texture(&mut ctx, constants::RGBA16F);
    let fbo = float_fbo(&mut ctx, tex);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, color);
    ctx.sync_framebuffer(fbo);
    let tex_ptr = tex_f16_ptr(&ctx, tex);
    let expected = plane_bits(&ctx, fbo);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.evict_inactive_fbo_targets(None);
    assert!(ctx
        .framebuffers
        .get(&fbo)
        .is_some_and(|fbo| fbo.target_evicted));
    ctx.ensure_fbo_hydrated(fbo);
    assert!(!ctx
        .framebuffers
        .get(&fbo)
        .is_some_and(|fbo| fbo.target_evicted));
    assert!(
        Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, tex)),
        "hydration copied the flipped F16 level"
    );
    assert_eq!(fbo_f16_ptr(&ctx, fbo), tex_ptr);
    assert_eq!(plane_bits(&ctx, fbo), expected);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Negative control: `GlQuality::exact()` still encodes Rgba16F FBO sync as F16 storage in
/// GL row order and keeps the FBO plane unshared.
#[test]
fn exact_rgba16f_fbo_sync_stores_f16_in_gl_orientation() {
    let mut ctx = quality_context(GlQuality::exact());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let tex = float_texture(&mut ctx, constants::RGBA16F);
    let fbo = float_fbo(&mut ctx, tex);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, [0.25, 0.5, 0.75, 1.0]);
    ctx.sync_framebuffer(fbo);
    let level = ctx
        .textures
        .get(&tex)
        .expect("texture")
        .test_level(0, 0)
        .expect("level 0");
    assert_eq!(level.format, TexFormat::Rgba16F);
    assert!(!level.y_flipped(), "exact sync keeps GL row order");
    assert!(
        matches!(&level.data, TexelData::F16(data) if data.len() == (W * H * 4) as usize),
        "exact sync must keep F16 storage"
    );
    assert_eq!(Rc::strong_count(fbo_f16_rc(&ctx, fbo)), 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

fn depth_texture(ctx: &mut GlContext) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT32F,
        W as i32,
        H as i32,
        constants::DEPTH_COMPONENT,
        constants::FLOAT,
        None,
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
    tex
}

fn depth_fbo(ctx: &mut GlContext, color: u32, depth: u32) -> u32 {
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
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
    fbo
}

fn fbo_depth_rc(ctx: &GlContext, fbo: u32) -> &Rc<Vec<f32>> {
    ctx.framebuffers
        .get(&fbo)
        .expect("fbo")
        .target
        .depth
        .as_ref()
        .expect("depth plane")
}

fn tex_depth_rc(ctx: &GlContext, texture: u32) -> &Rc<Vec<f32>> {
    let level = ctx
        .textures
        .get(&texture)
        .expect("texture")
        .test_level(0, 0)
        .expect("level 0");
    match &level.data {
        TexelData::Depth(rc) => rc,
        other => panic!("expected Depth level storage, got {other:?}"),
    }
}

/// Balanced depth sync shares the FBO plane `Rc` with its texture in O(1). A draw that
/// samples that texture keeps the plane shared and isolates the depth write through
/// copy-on-write; a later clear releases the stale reference and re-shares the new plane.
#[test]
fn balanced_fbo_depth_sync_shares_plane_and_cows_on_write() {
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let color = float_texture(&mut ctx, constants::RGBA16F);
    let depth = depth_texture(&mut ctx);
    let fbo = depth_fbo(&mut ctx, color, depth);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.enable(constants::DEPTH_TEST);
    draw_solid(&mut ctx, solid, [0.0, 0.0, 0.0, 1.0]);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_depth_rc(&ctx, fbo), tex_depth_rc(&ctx, depth)),
        "depth sync copied the plane instead of sharing it"
    );
    let snapshot = tex_depth_rc(&ctx, depth).as_slice().to_vec();
    assert!(
        snapshot.iter().any(|&z| z != 1.0),
        "the draw must write depth before sharing"
    );

    // Holding an extra shared reference forces copy-on-write when the FBO writes depth.
    let held = Rc::clone(tex_depth_rc(&ctx, depth));
    ctx.clear_depth(0.75);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        !Rc::ptr_eq(fbo_depth_rc(&ctx, fbo), &held),
        "a shared depth plane with an external reference must copy on write"
    );
    assert_eq!(held.as_slice(), snapshot.as_slice());
    drop(held);
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_depth_rc(&ctx, fbo), tex_depth_rc(&ctx, depth)),
        "re-sync after clear shares the new depth plane"
    );
    assert!(tex_depth_rc(&ctx, depth).iter().all(|&z| z == 0.25));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

fn rgba8_texture(ctx: &mut GlContext) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        W as i32,
        H as i32,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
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
    tex
}

fn rgba8_fbo(ctx: &mut GlContext, color: u32) -> u32 {
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        color,
        0,
    );
    fbo
}

fn fbo_rgba8_rc(ctx: &GlContext, fbo: u32) -> &Rc<Vec<u8>> {
    let fbo = ctx.framebuffers.get(&fbo).expect("fbo");
    match fbo.target.colors[0].as_ref().expect("color plane") {
        ColorPlane::Rgba8(px) => px.shared_rc(),
        ColorPlane::Rgba32F(_) | ColorPlane::Rgba16F(_) => panic!("expected Rgba8 plane"),
    }
}

fn tex_rgba8_rc(ctx: &GlContext, texture: u32) -> &Rc<Vec<u8>> {
    let level = ctx
        .textures
        .get(&texture)
        .expect("texture")
        .test_level(0, 0)
        .expect("level 0");
    match &level.data {
        TexelData::U8(rc) => rc,
        other => panic!("expected U8 level storage, got {other:?}"),
    }
}

/// Balanced RGBA8 sync shares the FBO color plane `Rc` with its texture in O(1). Holding an
/// extra reference forces copy-on-write on the next clear; dropping it re-shares the plane.
#[test]
fn balanced_fbo_rgba8_sync_shares_plane_and_cows_on_write() {
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let color = rgba8_texture(&mut ctx);
    let fbo = rgba8_fbo(&mut ctx, color);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, [0.25, 0.5, 0.75, 1.0]);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_rgba8_rc(&ctx, fbo), tex_rgba8_rc(&ctx, color)),
        "RGBA8 sync copied the plane instead of sharing it"
    );
    let snapshot = tex_rgba8_rc(&ctx, color).as_slice().to_vec();
    assert!(
        snapshot.iter().any(|&b| b != 0),
        "the draw must write color before sharing"
    );

    // Holding an extra shared reference forces copy-on-write when the FBO clears.
    let held = Rc::clone(tex_rgba8_rc(&ctx, color));
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        !Rc::ptr_eq(fbo_rgba8_rc(&ctx, fbo), &held),
        "a shared RGBA8 plane with an external reference must copy on write"
    );
    assert_eq!(held.as_slice(), snapshot.as_slice());
    drop(held);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_rgba8_rc(&ctx, fbo), tex_rgba8_rc(&ctx, color)),
        "re-sync after clear shares the new RGBA8 plane"
    );
    let bytes = tex_rgba8_rc(&ctx, color);
    assert_eq!(bytes.len(), (W * H * 4) as usize);
    let first = &bytes[..4];
    assert!(first.iter().any(|&b| b != 0), "the clear must write color");
    assert!(bytes.chunks_exact(4).all(|px| px == first));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Balanced RGBA16F sync shares the FBO color plane `Rc` with its texture in O(1) at
/// 8 bytes per texel. Holding an extra reference forces copy-on-write on the next clear;
/// dropping it re-shares the plane.
#[test]
fn balanced_fbo_rgba16f_sync_shares_plane_and_cows_on_write() {
    let mut ctx = quality_context(GlQuality::balanced());
    bind_fullscreen_quad(&mut ctx);
    let solid = solid_program(&mut ctx);
    let color = float_texture(&mut ctx, constants::RGBA16F);
    let fbo = float_fbo(&mut ctx, color);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    draw_solid(&mut ctx, solid, [0.25, 0.5, 0.75, 1.0]);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, color)),
        "RGBA16F sync copied the plane instead of sharing it"
    );
    let snapshot = tex_f16_rc(&ctx, color).as_slice().to_vec();
    assert!(
        snapshot.iter().any(|&h| h != 0),
        "the draw must write color before sharing"
    );

    // Holding an extra shared reference forces copy-on-write when the FBO clears.
    let held = Rc::clone(tex_f16_rc(&ctx, color));
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        !Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), &held),
        "a shared RGBA16F plane with an external reference must copy on write"
    );
    assert_eq!(held.as_slice(), snapshot.as_slice());
    drop(held);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.sync_framebuffer(fbo);
    assert!(
        Rc::ptr_eq(fbo_f16_rc(&ctx, fbo), tex_f16_rc(&ctx, color)),
        "re-sync after clear shares the new RGBA16F plane"
    );
    let halves = tex_f16_rc(&ctx, color);
    assert_eq!(halves.len(), (W * H * 4) as usize);
    let first = &halves[..4];
    assert!(first.iter().any(|&h| h != 0), "the clear must write color");
    assert!(halves.chunks_exact(4).all(|px| px == first));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}
