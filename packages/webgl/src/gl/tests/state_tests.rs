// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Display, clip cache, dedup, FBO sync, and bloom tests.

use super::*;

/// A same-size resize still clears the drawing buffer color, depth, and stencil.
#[test]
fn resize_clears_the_drawing_buffer_at_the_same_size() {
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
    ctx.clear_color(1.0, 0.0, 0.0, 0.25);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.clear_stencil(7);
    ctx.clear(constants::STENCIL_BUFFER_BIT);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 64]);
    ctx.resize(4, 4).expect("same-size resize");
    assert_eq!(
        ctx.read_pixels(0, 0, 1, 1),
        vec![0, 0, 0, 0],
        "same-size resize must clear color"
    );
    ctx.default_target.materialize_all();
    assert!(ctx
        .default_target
        .depth
        .as_ref()
        .expect("depth")
        .iter()
        .all(|d| *d == 1.0));
    assert!(ctx
        .default_target
        .stencil
        .as_ref()
        .expect("stencil")
        .iter()
        .all(|s| *s == 0));

    // Negative control: a changed size still resets the drawing buffer.
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.resize(8, 8).expect("resize");
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 0, 0]);
}

/// `texSubImage3D` updates only the selected layer of a `TEXTURE_2D_ARRAY`.
#[test]
fn tex_sub_image_3d_writes_only_the_selected_array_layer() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
    ctx.tex_storage_3d(constants::TEXTURE_2D_ARRAY, 1, constants::RGBA8, 2, 2, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let blue = [0u8, 0, 255, 255].repeat(4);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        1,
        2,
        2,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &blue,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("array texture");
    let mut layer0 = vec![1u8; 16];
    let mut layer1 = vec![0u8; 16];
    assert!(texture.copy_layer_rgba8_flipped(0, 0, &mut layer0));
    assert!(texture.copy_layer_rgba8_flipped(0, 1, &mut layer1));
    assert!(layer0.iter().all(|b| *b == 0), "slice z=0 was modified");
    assert_eq!(layer1, blue, "slice z=1 was not updated");
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    // Negative controls: a negative slice and a zero depth are INVALID_VALUE.
    ctx.tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        -1,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[255, 0, 0, 255],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        1,
        1,
        0,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[255, 0, 0, 255],
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        1,
        1,
        -1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[255, 0, 0, 255],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

/// An overlapping same-FBO blit snapshots the source so it never smears pixels.
#[test]
fn same_fbo_overlapping_blit_copies_from_a_snapshot() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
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
    ctx.enable(constants::SCISSOR_TEST);
    ctx.scissor(0, 0, 4, 4);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.scissor(4, 0, 4, 4);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.disable(constants::SCISSOR_TEST);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo);
    ctx.blit_framebuffer(
        0,
        0,
        4,
        4,
        2,
        0,
        6,
        4,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    let pixels = ctx.read_pixels(0, 0, 8, 4);
    for row in 0..4 {
        let base = row * 8 * 4;
        for col in 0..8 {
            let px = &pixels[base + col * 4..base + col * 4 + 4];
            let want: [u8; 4] = if col < 4 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            assert_eq!(px, &want, "row {row} col {col}");
        }
    }
}

/// Specialized fragment variants are reused on repeat draws and dropped on relink.
#[test]
fn fs_spec_cache_reuses_variants_and_relink_invalidates() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(&mut ctx, FOG_VS, FOG_FS);
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    let off = draw_fog(&mut ctx, prog, 0.0);
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        1
    );
    assert_eq!(draw_fog(&mut ctx, prog, 0.0), off);
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        1,
        "repeat draws must reuse the cached variant"
    );
    let on = draw_fog(&mut ctx, prog, 1.0);
    assert_ne!(on, off, "the fog gate must change the pixel");
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        2
    );
    assert_eq!(draw_fog(&mut ctx, prog, 1.0), on);
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        2
    );
    assert_eq!(off, draw_fog_base(&mut ctx, prog, 0.0));
    assert_eq!(on, draw_fog_base(&mut ctx, prog, 1.0));

    // Relinking the same source drops every cached specialization.
    assert!(ctx.link_program(prog));
    assert!(ctx
        .programs
        .get(&prog)
        .expect("program")
        .fs_spec_cache
        .is_empty());
    assert_eq!(draw_fog(&mut ctx, prog, 0.0), off);
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        1
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

/// Draw buffers outside `drawBuffers` stay unuploaded; only mapped planes sync.
#[test]
fn mrt_draw_buffers_subset_leaves_untouched_attachment_unuploaded() {
    let mut ctx = context(GlApi::WebGl2);
    let mut textures = [0u32; 3];
    for texture in &mut textures {
        let id = ctx.create_texture();
        *texture = id;
        ctx.bind_texture(constants::TEXTURE_2D, id);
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
    }
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    for (index, &texture) in textures.iter().enumerate() {
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0 + index as u32,
            constants::TEXTURE_2D,
            texture,
            0,
        );
    }
    ctx.draw_buffers(&[
        constants::COLOR_ATTACHMENT1,
        constants::NONE,
        constants::COLOR_ATTACHMENT2,
    ]);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert!(ctx.dirty_fbos.contains(&fbo), "binding away must stay lazy");
    ctx.sync_framebuffer(fbo);
    assert!(ctx.dirty_fbos.is_empty());
    let first_pixel = |ctx: &GlContext, id: u32| -> [u8; 4] {
        let (_, _, bytes) = ctx
            .textures
            .get(&id)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("texture readback");
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    };
    assert_eq!(
        first_pixel(&ctx, textures[0]),
        [0, 0, 0, 0],
        "attachment outside drawBuffers must stay untouched"
    );
    assert_eq!(first_pixel(&ctx, textures[1]), [255, 0, 0, 255]);
    assert_eq!(first_pixel(&ctx, textures[2]), [255, 0, 0, 255]);
}

/// A blit reads the FBO target directly; sampling the attachment uploads it lazily.
#[test]
fn blit_reads_target_without_upload_and_sampling_syncs_attachment() {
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
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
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
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    let (_, _, bytes) = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("texture readback");
    assert_eq!(
        &bytes[0..4],
        &[0, 0, 0, 0],
        "blit must read the target instead of uploading the texture"
    );

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 4, 4);
    let location = ctx.get_uniform_location(prog, "u_tex");
    ctx.active_texture(constants::TEXTURE0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.uniform1i(location, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(2, 2, 1, 1), vec![255, 0, 0, 255]);
    assert!(
        ctx.dirty_fbos.is_empty(),
        "sampling must sync the attachment"
    );
}

/// Reattaching or overwriting an attachment flushes pending pixels before the refresh.
#[test]
fn fbo_reattach_and_texture_overwrite_keep_latest_pixels() {
    let mut ctx = context(GlApi::WebGl2);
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
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    // Reattaching while dirty syncs first, so the refresh keeps the red clear.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let (_, _, bytes) = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("texture readback");
    assert_eq!(&bytes[0..4], &[255, 0, 0, 255]);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let blue = [0u8, 0, 255, 255].repeat(4);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&blue),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 255, 255]);
}

/// A cached clip entry keys on the VAO layout, so moving an attribute offset re-draws.
#[test]
fn clip_cache_rekeys_when_vao_layout_changes_without_buffer_write() {
    let mut ctx = clip_position_context(8);
    let verts = [
        [-0.9f32, -0.9, 0.0, 1.0],
        [-0.1, -0.9, 0.0, 1.0],
        [-0.5, 0.9, 0.0, 1.0],
        [0.1, -0.9, 0.0, 1.0],
        [0.9, -0.9, 0.0, 1.0],
        [0.5, 0.9, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let left = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(ctx.clip_cache_hits, 0, "the first draw shades");
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.clip_cache_hits, 1, "the repeat draw hits the cache");
    assert_eq!(
        ctx.read_pixels(0, 0, 8, 8),
        left,
        "the hit is bit-identical"
    );

    // Moving the attribute offset changes only the VAO layout, never the buffer version.
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 48);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.clip_cache_hits, 1,
        "a VAO layout change must miss the cache"
    );
    let right = ctx.read_pixels(0, 0, 8, 8);
    assert_ne!(
        right, left,
        "the moved offset must draw the second triangle"
    );
    assert_eq!(
        &right[(4 * 8 + 1) * 4..][..4],
        &[0, 0, 0, 255],
        "left half stays blank"
    );
    assert_ne!(
        &right[(4 * 8 + 6) * 4..][..4],
        &[0, 0, 0, 255],
        "right half paints"
    );
}

/// A cached dense dedup mapping keeps its nonzero minimum index across repeat draws.
#[test]
fn dedup_cache_hit_reuses_nonzero_min_index() {
    let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut bytes = Vec::new();
    for _ in 0..100 {
        for value in [10.0f32, 10.0] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0, 3.0, 3.0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    let ibo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
    let mut indices = Vec::new();
    for _ in 0..6 {
        indices.extend_from_slice(&[100u32, 101, 102, 100, 102, 103]);
    }
    upload_short_indices(&mut ctx, &indices);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let first_gen = ctx.dedup_gen;
    assert!(ctx.dedup_cache_valid, "dense dedup input must be cached");
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.dedup_gen, first_gen,
        "repeat indices reuse the cached mapping"
    );
    assert_eq!(
        center_pixel(&mut ctx),
        [255, 0, 0, 255],
        "cached min index is kept"
    );
}

/// Repeat indexed draws reuse the dense dedup mapping; changed indices rebuild it.
#[test]
fn dedup_cache_reuses_repeat_indexed_draws_and_invalidates_on_index_change() {
    // Budget below the clip-cache floor, so every draw reaches the dedup builder.
    let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let verts = [
        [-1.0f32, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [-1.0, 1.0, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    let ibo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
    let indices: Vec<u32> = (0..36).map(|i| (i % 4) as u32).collect();
    upload_short_indices(&mut ctx, &indices);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let first_gen = ctx.dedup_gen;
    let first_matches = ctx.index_matches;
    assert!(ctx.dedup_cache_valid, "dense dedup input must be cached");
    assert!(
        ctx.dedup_cache_key.is_some(),
        "keyed draw must cache the input identity"
    );
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.dedup_gen, first_gen,
        "repeat indices must reuse the cached remap"
    );
    assert_eq!(
        ctx.index_matches, first_matches,
        "a keyed repeat draw must skip comparing index bytes"
    );
    let changed: Vec<u32> = (0..36).map(|i| ((i + 1) % 4) as u32).collect();
    let bytes: Vec<u8> = changed
        .iter()
        .flat_map(|index| (*index as u16).to_le_bytes())
        .collect();
    ctx.buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &bytes);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_ne!(
        ctx.dedup_gen, first_gen,
        "changed indices must rebuild the remap"
    );
    assert!(
        ctx.index_matches > first_matches,
        "a buffer write must recheck the cached indices"
    );
}

/// Repeated element draws reuse the staged decoded indices until the scratch or buffer changes.
#[test]
fn repeated_element_draw_reuses_decoded_indices() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut verts = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        verts.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    let mut index_bytes = Vec::new();
    for index in 0..3u16 {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.index_decodes, 1);
    assert!(ctx.index_scratch_source.is_some());
    let pixels = ctx.read_pixels(0, 0, 8, 8);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.index_decodes, 1,
        "repeat draw must reuse the staged indices"
    );
    assert_eq!(ctx.read_pixels(0, 0, 8, 8), pixels);

    // A sequential draw rewrites the shared scratch, so the next element draw decodes again.
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert!(ctx.index_scratch_source.is_none());
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.index_decodes, 2,
        "a sequential draw must invalidate the staged decode"
    );
    // A buffer write invalidates the staged source even when the bytes are unchanged.
    ctx.buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &index_bytes);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.index_decodes, 3,
        "a buffer write must invalidate the staged decode"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Sequential indexed draws cache exact metadata, reuse the decode, and match `drawArrays`.
#[test]
fn sequential_indexed_draw_caches_meta_and_matches_draw_arrays() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    upload_short_indices(&mut ctx, &[0, 1, 2]);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let meta = IndexScratchMeta {
        range: Some((0, 2)),
        has_restart: false,
        sequential: true,
    };
    assert_eq!(ctx.index_scratch_meta, meta);
    assert_eq!(ctx.index_decodes, 1);
    let indexed = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(&indexed[(4 * 8 + 4) * 4..][..4], &[255, 0, 0, 255]);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.index_decodes, 1, "repeat draw hits the staged cache");
    assert_eq!(ctx.index_scratch_meta, meta);
    assert_eq!(ctx.read_pixels(0, 0, 8, 8), indexed);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.read_pixels(0, 0, 8, 8), indexed, "matches drawArrays");
    assert_eq!(ctx.index_scratch_meta, IndexScratchMeta::default());
}

/// Non-sequential indexed draws cache metadata while keeping the dense dedup cache.
#[test]
fn non_sequential_indexed_draw_keeps_dedup_cache_and_meta() {
    let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let verts = [
        [-1.0f32, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [-1.0, 1.0, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    let indices: Vec<u32> = (0..36).map(|i| (i % 4) as u32).collect();
    upload_short_indices(&mut ctx, &indices);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let meta = IndexScratchMeta {
        range: Some((0, 3)),
        has_restart: false,
        sequential: false,
    };
    assert_eq!(ctx.index_scratch_meta, meta);
    assert!(ctx.dedup_cache_valid, "dense dedup input must be cached");
    assert!(ctx.dedup_cache_key.is_some());
    let first_gen = ctx.dedup_gen;
    let first_matches = ctx.index_matches;
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.index_decodes, 1, "repeat draw hits the staged cache");
    assert_eq!(ctx.index_scratch_meta, meta);
    assert_eq!(ctx.dedup_gen, first_gen, "dedup remap is reused");
    assert_eq!(
        ctx.index_matches, first_matches,
        "keyed repeat skips the index compare"
    );
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
}

/// A WebGL 2 restart sentinel is recorded in the metadata and keeps restart splitting.
#[test]
fn webgl2_restart_sentinel_marks_meta_and_splits_runs() {
    let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let verts = [
        [-1.0f32, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [-1.0, 1.0, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);

    // Reference: draw the two runs as separate element draws with no sentinel.
    let first_ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, first_ebo);
    upload_short_indices(&mut ctx, &[0, 1, 2]);
    let second_ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, second_ebo);
    upload_short_indices(&mut ctx, &[0, 2, 3]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, first_ebo);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, second_ebo);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let reference = ctx.read_pixels(0, 0, 8, 8);
    assert!(reference[(2 * 8 + 1) * 4] > 200, "first run paints");
    assert!(reference[(5 * 8 + 6) * 4] > 200, "second run paints");

    // One draw with a restart sentinel between the runs must paint the same pixels.
    let restart_ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, restart_ebo);
    upload_short_indices(&mut ctx, &[0, 1, 2, 0xFFFF, 0, 2, 3]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 7, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.index_scratch_meta,
        IndexScratchMeta {
            range: Some((0, 3)),
            has_restart: true,
            sequential: false,
        }
    );
    assert_eq!(
        ctx.read_pixels(0, 0, 8, 8),
        reference,
        "runs split on sentinel"
    );
}

/// Element buffer writes invalidate the staged source and recompute the cached metadata.
#[test]
fn element_buffer_write_recomputes_scratch_meta() {
    let mut ctx = make_context(8, 8, GlApi::WebGl2, true, true, 1_000_000);
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let verts = [
        [-1.0f32, -1.0, 0.0, 1.0],
        [1.0, -1.0, 0.0, 1.0],
        [1.0, 1.0, 0.0, 1.0],
        [-1.0, 1.0, 0.0, 1.0],
    ];
    upload_clip_verts(&mut ctx, &verts);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    upload_short_indices(&mut ctx, &[0, 1, 2]);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.index_decodes, 1);
    let first_source = ctx.index_scratch_source.expect("staged source");
    assert_eq!(
        ctx.index_scratch_meta,
        IndexScratchMeta {
            range: Some((0, 2)),
            has_restart: false,
            sequential: true,
        }
    );
    let encode = |indices: &[u32]| -> Vec<u8> {
        indices
            .iter()
            .flat_map(|index| (*index as u16).to_le_bytes())
            .collect()
    };

    ctx.buffer_sub_data(constants::ELEMENT_ARRAY_BUFFER, 0, &encode(&[0, 1, 3]));
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.index_decodes, 2,
        "subdata invalidates the staged decode"
    );
    assert_ne!(ctx.index_scratch_source, Some(first_source));
    assert_eq!(
        ctx.index_scratch_meta,
        IndexScratchMeta {
            range: Some((0, 3)),
            has_restart: false,
            sequential: false,
        }
    );

    let second_source = ctx.index_scratch_source.expect("recomputed source");
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &encode(&[0, 2, 1]));
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.index_decodes, 3,
        "buffer_data invalidates the staged decode"
    );
    assert_ne!(ctx.index_scratch_source, Some(second_source));
    assert_eq!(
        ctx.index_scratch_meta,
        IndexScratchMeta {
            range: Some((0, 2)),
            has_restart: false,
            sequential: false,
        }
    );
}

/// A cached attribute layout refreshes buffer slices and rebuilds after pointer changes.
#[test]
fn cached_attribute_layout_refreshes_slices_and_rebuilds_on_pointer_change() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let interleaved = |first: [f32; 6], second: [f32; 6]| -> Vec<u8> {
        let mut bytes = Vec::new();
        for values in [first, second] {
            for pair in values.chunks_exact(2) {
                bytes.extend_from_slice(&pair[0].to_le_bytes());
                bytes.extend_from_slice(&pair[1].to_le_bytes());
                bytes.extend_from_slice(&0.0f32.to_le_bytes());
                bytes.extend_from_slice(&0.0f32.to_le_bytes());
            }
        }
        bytes
    };
    let offscreen = [-3.0f32, -3.0, -3.0, -3.0, -3.0, -3.0];
    let covering = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0];
    ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, covering));
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
    let first_layout = ctx.resolved_attribs_key.expect("resolved layout cached");
    assert_eq!(ctx.attribute_layout_key, Some(first_layout));

    // A pointer change moves attribute 0 to the covering triangle and rebuilds the layout.
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 16, 48);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    let second_layout = ctx.resolved_attribs_key.expect("resolved layout cached");
    assert_ne!(
        second_layout, first_layout,
        "a pointer change must rebuild the layout"
    );

    // Same layout, new buffer contents: the cached layout must read the new slices.
    ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, offscreen));
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.resolved_attribs_key, Some(second_layout));
    assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
    ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved(offscreen, covering));
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
}

/// Repeated textured draws resolve the current texture binding on each draw.
#[test]
fn repeated_textured_draws_use_current_bound_textures() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,v_uv);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    let location = ctx.get_uniform_location(prog, "u_tex");
    ctx.active_texture(constants::TEXTURE0);
    ctx.uniform1i(location, 0);
    let red = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, red);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[255u8, 0, 0, 255].repeat(4)),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    let blue = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, blue);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[0u8, 0, 255, 255].repeat(4)),
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR as i32,
    );
    ctx.bind_texture(constants::TEXTURE_2D, red);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    ctx.bind_texture(constants::TEXTURE_2D, blue);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [0, 0, 255, 255]);
}

/// The SIMD slice encoder matches `f32_to_f16` on edges, subnormals and rounding ties.
#[test]
fn f32_to_f16_simd_matches_scalar_on_edge_and_tie_values() {
    let mut values: Vec<f32> = vec![
        0.0,
        -0.0,
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        f32::from_bits(0x3880_0000),
        f32::from_bits(0x3880_0001),
        f32::from_bits(0x477f_efff),
        f32::from_bits(0x477f_f000),
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
    ];
    for bits in [
        0x0000_1000u32,
        0x0000_1001,
        0x0000_2000,
        0x007f_f000,
        0x007f_ffff,
        0x0080_0000,
        0x3300_0000,
        0x3300_1000,
        0x3300_1001,
        0x3300_2000,
    ] {
        values.push(f32::from_bits(bits));
        values.push(f32::from_bits(bits | 0x8000_0000));
    }
    for half in 0u32..=0xffff {
        let value = crate::texture::f16_to_f32(half as u16);
        values.push(value);
        values.push(-value);
    }
    for exponent in 0u32..=30 {
        for mantissa in [0x0000u32, 0x0fff, 0x1000, 0x1001, 0x1fff] {
            let bits = ((exponent + 112) << 23) | mantissa;
            values.push(f32::from_bits(bits));
            values.push(f32::from_bits(bits | 0x8000_0000));
        }
    }
    for pad in 0..4 {
        let mut sample = values.clone();
        sample.extend(core::iter::repeat_n(0.5f32, pad));
        let mut out = vec![0u8; sample.len() * 2];
        f32_to_f16_slice(&sample, &mut out);
        for (index, &value) in sample.iter().enumerate() {
            let got = u16::from_le_bytes([out[index * 2], out[index * 2 + 1]]);
            let want = crate::texture::f32_to_f16(value);
            assert_eq!(got, want, "bits {:#010x} pad {pad}", value.to_bits());
        }
    }
}

/// The SIMD slice decoder matches `f16_to_f32` for every half bit pattern.
#[test]
fn f16_to_f32_simd_matches_scalar_for_all_65536_patterns() {
    let patterns: Vec<u16> = (0u32..=0xffff).map(|value| value as u16).collect();
    for pad in 0..4 {
        let mut sample = patterns.clone();
        sample.extend(core::iter::repeat_n(0x3c00u16, pad));
        let mut out = vec![0.0f32; sample.len()];
        f16_to_f32_slice(&sample, &mut out);
        for (index, &bits) in sample.iter().enumerate() {
            let want = crate::texture::f16_to_f32(bits);
            assert_eq!(
                out[index].to_bits(),
                want.to_bits(),
                "half {bits:#06x} pad {pad}"
            );
        }
    }
}

pub(super) fn half_float_fbo(ctx: &mut GlContext) -> (u32, u32) {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        8,
        8,
        constants::RGBA,
        constants::HALF_FLOAT,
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
    (tex, fbo)
}

/// Evicted FBOs skip hydration for a full clear, but a scissored clear hydrates first.
#[test]
fn evicted_fbo_clear_skips_full_hydration_and_keeps_scissored_pixels() {
    let mut ctx = context(GlApi::WebGl2);
    enable_test_extensions(&mut ctx);
    let (_, fbo) = half_float_fbo(&mut ctx);
    assert_eq!(
        ctx.fbo_hydrate_copies, 0,
        "zeroed texture attachment needs no hydration"
    );
    let blue = solid_program(&mut ctx, 0.0, 0.0, 1.0, 1.0);
    ctx.use_program(blue);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    ctx.evict_inactive_fbo_targets(None);
    assert!(ctx.framebuffers.get(&fbo).expect("fbo").target_evicted);

    // A full clear overwrites the whole plane, so hydration copies are retired.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let before = ctx.fbo_hydrate_copies;
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(
        ctx.fbo_hydrate_copies, before,
        "full clear must skip hydration"
    );
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![255, 0, 0, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Negative control: a scissored clear keeps the old pixels, so hydration must run.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.use_program(blue);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    ctx.evict_inactive_fbo_targets(None);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let before = ctx.fbo_hydrate_copies;
    ctx.enable(constants::SCISSOR_TEST);
    ctx.scissor(2, 2, 2, 2);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.disable(constants::SCISSOR_TEST);
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before + 1,
        "scissored clear hydrates the plane"
    );
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 0, 255, 255]);
    assert_eq!(ctx.read_pixels(2, 2, 1, 1), vec![255, 0, 0, 255]);
}

/// Unrelated texture edits and re-attaches skip refresh; attached edits and shared FBOs reload.
#[test]
fn fbo_refresh_skips_unrelated_edits_and_reloads_external_mutations() {
    let mut ctx = context(GlApi::WebGl2);
    enable_test_extensions(&mut ctx);
    let (tex, fbo) = half_float_fbo(&mut ctx);
    let blue = solid_program(&mut ctx, 0.0, 0.0, 1.0, 1.0);
    ctx.use_program(blue);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 0.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    // Re-attaching the same image and editing another level retire the refresh copy.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let before = ctx.fbo_hydrate_copies;
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    assert_eq!(
        ctx.fbo_hydrate_copies, before,
        "same attachment must not refresh"
    );
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        1,
        constants::RGBA8,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(
        ctx.fbo_hydrate_copies, before,
        "unrelated level edit must not refresh"
    );

    // Negative control: texSubImage2D on the attached level forces a refresh.
    let green = [0u8, 0, 0, 60, 0, 0, 0, 60].repeat(4);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        2,
        2,
        constants::RGBA,
        constants::HALF_FLOAT,
        &green,
    );
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before + 1,
        "attached texSubImage2D refreshes"
    );
    let pixels = ctx.read_pixels_typed(0, 0, 8, 8, constants::RGBA, constants::FLOAT);
    let floats: Vec<[f32; 4]> = pixels
        .chunks_exact(16)
        .map(|c| {
            [
                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                f32::from_le_bytes([c[8], c[9], c[10], c[11]]),
                f32::from_le_bytes([c[12], c[13], c[14], c[15]]),
            ]
        })
        .collect();
    assert!(
        floats.contains(&[0.0, 1.0, 0.0, 1.0]),
        "refreshed target must pick up the sub-image"
    );

    // A second FBO sharing the texture marks the first stale on sync.
    let shared = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, shared);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    let green_prog = solid_program(&mut ctx, 0.0, 1.0, 0.0, 1.0);
    ctx.use_program(green_prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(shared);
    assert!(
        ctx.framebuffers.get(&fbo).expect("fbo").attachments_stale,
        "shared texture write must mark the other FBO stale"
    );
    let before = ctx.fbo_hydrate_copies;
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 255]);
    assert!(
        ctx.fbo_hydrate_copies > before,
        "stale FBO must hydrate the shared pixels"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Cubemap face switches reuse the target and skip hydration before a full clear.
#[test]
fn cubemap_face_switch_reuses_target_and_skips_clear_hydration() {
    let mut ctx = context(GlApi::WebGl2);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    for face in [
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_X,
        constants::TEXTURE_CUBE_MAP_POSITIVE_Y,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_Y,
        constants::TEXTURE_CUBE_MAP_POSITIVE_Z,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_Z,
    ] {
        ctx.tex_image_2d(
            face,
            0,
            constants::RGBA8,
            4,
            4,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
    }
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 4, 4);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        cube,
        0,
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
    ctx.viewport(0, 0, 4, 4);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    let (color_ptr, depth_ptr) = {
        let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
        let color_ptr = match target.colors[0].as_ref().expect("color") {
            ColorPlane::Rgba8(buf) => buf.bytes.as_ptr() as usize,
            _ => panic!("expected rgba8 target"),
        };
        let depth_ptr = target.depth.as_ref().expect("depth").as_ptr() as usize;
        (color_ptr, depth_ptr)
    };

    let before = ctx.fbo_hydrate_copies;
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_X,
        cube,
        0,
    );
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    assert_eq!(
        ctx.fbo_hydrate_copies, before,
        "full clear must skip face hydration"
    );
    {
        let target = &ctx.framebuffers.get(&fbo).expect("fbo").target;
        let color_ptr_after = match target.colors[0].as_ref().expect("color") {
            ColorPlane::Rgba8(buf) => buf.bytes.as_ptr() as usize,
            _ => panic!("expected rgba8 target"),
        };
        let depth_ptr_after = target.depth.as_ref().expect("depth").as_ptr() as usize;
        assert_eq!(
            color_ptr_after, color_ptr,
            "face switch must reuse the color plane"
        );
        assert_eq!(
            depth_ptr_after, depth_ptr,
            "face switch must reuse the depth plane"
        );
    }
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![0, 255, 0, 255]);

    // Negative control: switching back without a clear hydrates the newly attached face.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        cube,
        0,
    );
    let before_negative = ctx.fbo_hydrate_copies;
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![255, 0, 0, 255]);
    assert!(
        ctx.fbo_hydrate_copies > before_negative,
        "a no-clear face switch must hydrate the attached face"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// `texSubImage2D` fast paths match the general sub-image reference bit for bit.
#[test]
fn tex_sub_image_2d_fast_paths_match_reference_uploads() {
    let mut ctx = context(GlApi::WebGl2);
    let full: Vec<u8> = (0..4 * 3 * 4).map(|i| (i * 37 + 11) as u8).collect();
    let sub: Vec<u8> = (0..2 * 2 * 4).map(|i| (i * 53 + 7) as u8).collect();
    type SubImageCase<'a> = (i32, i32, i32, i32, &'a [u8], bool, bool);
    let cases: [SubImageCase<'_>; 6] = [
        (0, 0, 4, 3, &full, false, false),
        (0, 0, 4, 3, &full, true, false),
        (1, 1, 2, 2, &sub, false, false),
        (1, 1, 2, 2, &sub, true, false),
        (0, 0, 4, 3, &full, false, true),
        (1, 1, 2, 2, &sub, true, true),
    ];
    for (x, y, w, h, data, flip_y, premultiply_alpha) in cases {
        let fast = ctx.create_texture();
        let reference = ctx.create_texture();
        for id in [fast, reference] {
            ctx.bind_texture(constants::TEXTURE_2D, id);
            ctx.tex_image_2d(
                constants::TEXTURE_2D,
                0,
                constants::RGBA8,
                4,
                3,
                constants::RGBA,
                constants::UNSIGNED_BYTE,
                None,
            );
        }
        ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, i32::from(flip_y));
        ctx.pixel_storei(
            constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL,
            i32::from(premultiply_alpha),
        );
        let unpack = ctx.unpack;
        ctx.bind_texture(constants::TEXTURE_2D, fast);
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            x,
            y,
            w,
            h,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            data,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let written = ctx
            .textures
            .get_mut(&reference)
            .expect("reference texture")
            .sub_image_2d_src(
                0,
                0,
                x as u32,
                y as u32,
                w as u32,
                h as u32,
                constants::RGBA,
                TexDataType::UnsignedByte,
                data,
                unpack,
            );
        assert_eq!(written, Ok(()));
        let fast_bytes = ctx.textures.get(&fast).expect("fast").copy_rgba8(0, 0);
        let reference_bytes = ctx
            .textures
            .get(&reference)
            .expect("reference")
            .copy_rgba8(0, 0);
        assert_eq!(fast_bytes, reference_bytes);
        assert_eq!(
            ctx.textures.get(&fast).expect("fast").level_bytes(0, 0),
            4 * 3 * 4
        );
    }
    ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 0);
    ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);

    // Negative control: immutable storage keeps its level count after a full replacement.
    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA8, 4, 3);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        4,
        3,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &full,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.textures.get(&immutable).expect("immutable").mip_count(),
        1
    );
    assert_eq!(
        ctx.textures
            .get(&immutable)
            .expect("immutable")
            .copy_rgba8(0, 0),
        Some((4, 3, full.clone()))
    );
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(
        ctx.textures.get(&immutable).expect("immutable").mip_count(),
        1,
        "immutable storage must keep its fixed level count"
    );
}

pub(super) const FBO_TEST_VS: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){gl_Position=vec4(a_pos,0.0,1.0);}";

pub(super) fn fbo_test_texture(ctx: &mut GlContext, fmt: u32, ty: u32) -> u32 {
    sized_fbo_texture(ctx, fmt, ty, 8, 8)
}

pub(super) fn sized_fbo_texture(
    ctx: &mut GlContext,
    fmt: u32,
    ty: u32,
    width: u32,
    height: u32,
) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        fmt,
        width as i32,
        height as i32,
        constants::RGBA,
        ty,
        None,
    );
    tex
}

pub(super) fn fbo_test_target(ctx: &mut GlContext, colors: &[u32]) -> u32 {
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    for (i, &tex) in colors.iter().enumerate() {
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0 + i as u32,
            constants::TEXTURE_2D,
            tex,
            0,
        );
    }
    if colors.len() > 1 {
        let bufs: Vec<u32> = (0..colors.len() as u32)
            .map(|i| constants::COLOR_ATTACHMENT0 + i)
            .collect();
        ctx.draw_buffers(&bufs);
    }
    fbo
}

#[test]
fn read_only_depth_draw_skips_depth_dirty_and_writeback() {
    let mut ctx = context(GlApi::WebGl2);
    let color = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 8, 8);
    let fbo = fbo_test_target(&mut ctx, &[color]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let prog = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.depth_mask(false);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    {
        let entry = ctx.framebuffers.get(&fbo).expect("fbo");
        assert_ne!(entry.fbo_dirty_mask & 1, 0, "color draw must be dirty");
        assert_eq!(
            entry.fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT,
            0,
            "depthMask(false) draw must not mark depth dirty"
        );
    }
    ctx.sync_framebuffer(fbo);
    assert_eq!(ctx.fbo_sync_color_uploads, 1);
    assert_eq!(ctx.fbo_sync_depth_uploads, 0);
    assert!(ctx.renderbuffers.get(&depth).expect("depth rb").zeroed);

    // Negative control: writing depth marks the plane and syncs it back.
    ctx.depth_mask(true);
    ctx.clear_depth(1.0);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_ne!(
        ctx.framebuffers.get(&fbo).expect("fbo").fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT,
        0
    );
    ctx.sync_framebuffer(fbo);
    assert_eq!(ctx.fbo_sync_depth_uploads, 1);
    let rb = ctx.renderbuffers.get(&depth).expect("depth rb");
    assert!(!rb.zeroed);
    assert!(rb.data.iter().any(|&byte| byte != 0));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn clear_write_masks_gate_dirty_planes() {
    let mut ctx = context(GlApi::WebGl2);
    let color = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 8, 8);
    let fbo = fbo_test_target(&mut ctx, &[color]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let dirty_mask = |ctx: &GlContext| ctx.framebuffers.get(&fbo).expect("fbo").fbo_dirty_mask;

    ctx.color_mask(false, false, false, false);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(dirty_mask(&ctx) & 1, 0, "masked-out color clear is a no-op");
    ctx.depth_mask(false);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    assert_eq!(
        dirty_mask(&ctx) & FBO_DEPTH_DIRTY_BIT,
        0,
        "masked-out depth clear is a no-op"
    );
    ctx.color_mask(true, true, true, true);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_ne!(dirty_mask(&ctx) & 1, 0);
    ctx.depth_mask(true);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    assert_ne!(dirty_mask(&ctx) & FBO_DEPTH_DIRTY_BIT, 0);

    // Negative controls for the `clearBufferfv` paths.
    ctx.sync_framebuffer(fbo);
    ctx.color_mask(false, false, false, false);
    ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(dirty_mask(&ctx) & 1, 0);
    ctx.color_mask(true, true, true, true);
    ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 1.0]);
    assert_ne!(dirty_mask(&ctx) & 1, 0);
    ctx.sync_framebuffer(fbo);
    ctx.depth_mask(false);
    ctx.clear_bufferfv(constants::DEPTH, 0, &[0.25]);
    assert_eq!(dirty_mask(&ctx) & FBO_DEPTH_DIRTY_BIT, 0);
    ctx.depth_mask(true);
    ctx.clear_bufferfv(constants::DEPTH, 0, &[0.25]);
    assert_ne!(dirty_mask(&ctx) & FBO_DEPTH_DIRTY_BIT, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn deferred_shared_depth_frame_copies_depth_once_without_writeback() {
    let mut ctx = context(GlApi::WebGl2);
    enable_test_extensions(&mut ctx);
    let albedo = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let normal = fbo_test_texture(&mut ctx, constants::RGBA16F, constants::HALF_FLOAT);
    let lit = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 8, 8);
    let g_fbo = fbo_test_target(&mut ctx, &[albedo, normal]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let lit_fbo = fbo_test_target(&mut ctx, &[lit]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let g_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nlayout(location=0) out vec4 c0;\n\
             layout(location=1) out vec4 c1;\nvoid main(){c0=vec4(1.0,0.0,0.0,1.0);\
             c1=vec4(0.0,1.0,0.0,1.0);}",
    );
    let light_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             uniform sampler2D t1;\nout vec4 c;\n\
             void main(){c=texture(t0,vec2(0.5))+texture(t1,vec2(0.5));}",
    );
    let t0 = ctx.get_uniform_location(light_prog, "t0");
    let t1 = ctx.get_uniform_location(light_prog, "t1");
    ctx.use_program(light_prog);
    ctx.uniform1i(t0, 0);
    ctx.uniform1i(t1, 1);
    let copy_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             out vec4 c;\nvoid main(){c=texture(t0,vec2(0.5));}",
    );
    let ct0 = ctx.get_uniform_location(copy_prog, "t0");
    ctx.use_program(copy_prog);
    ctx.uniform1i(ct0, 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    let frame = |ctx: &mut GlContext, depth_clear: f32| {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, g_fbo);
        ctx.enable(constants::DEPTH_TEST);
        ctx.depth_func(constants::LESS);
        ctx.depth_mask(true);
        ctx.color_mask(true, true, true, true);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear_depth(depth_clear);
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.depth_mask(false);
        ctx.use_program(g_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, lit_fbo);
        ctx.depth_mask(false);
        ctx.depth_func(constants::GREATER);
        ctx.clear_color(0.03, 0.04, 0.07, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, albedo);
        ctx.active_texture(constants::TEXTURE1);
        ctx.bind_texture(constants::TEXTURE_2D, normal);
        ctx.use_program(light_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.disable(constants::DEPTH_TEST);
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, lit);
        ctx.use_program(copy_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    };
    let before = (
        ctx.fbo_hydrate_copies,
        ctx.fbo_sync_color_uploads,
        ctx.fbo_sync_depth_uploads,
        ctx.fbo_target_builds,
    );
    frame(&mut ctx, 0.25);
    assert!(close(
        ctx.framebuffers
            .get(&lit_fbo)
            .expect("lit")
            .target
            .depth
            .as_ref()
            .expect("depth")[0],
        0.25
    ));
    frame(&mut ctx, 0.75);
    assert!(close(
        ctx.framebuffers
            .get(&lit_fbo)
            .expect("lit")
            .target
            .depth
            .as_ref()
            .expect("depth")[0],
        0.75
    ));
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before.0 + 2,
        "each frame copies the shared depth plane once, directly from the g-buffer"
    );
    assert_eq!(ctx.fbo_sync_color_uploads, before.1 + 6);
    assert_eq!(ctx.fbo_sync_depth_uploads, before.2);
    assert_eq!(ctx.fbo_target_builds, before.3);
    assert_eq!(
        ctx.framebuffers.get(&lit_fbo).expect("lit").fbo_dirty_mask,
        0,
        "read-only depth draw leaves no stale depth dirty bit"
    );
    assert_ne!(
        ctx.framebuffers.get(&g_fbo).expect("g").fbo_dirty_mask & FBO_DEPTH_DIRTY_BIT,
        0,
        "the g-buffer depth pass still marks depth dirty"
    );
    assert!(ctx.renderbuffers.get(&depth).expect("depth rb").zeroed);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn clear_skips_lit_texture_hydration_but_hydrates_shared_depth() {
    let mut ctx = context(GlApi::WebGl2);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 8, 8);
    let g_tex = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let g_fbo = fbo_test_target(&mut ctx, &[g_tex]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.sync_framebuffer(g_fbo);
    assert!(!ctx.renderbuffers.get(&depth).expect("depth rb").zeroed);

    let lit = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, lit);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&[7u8; 8 * 8 * 4]),
    );
    let lit_fbo = fbo_test_target(&mut ctx, &[lit]);
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    ctx.framebuffers
        .get_mut(&lit_fbo)
        .expect("lit")
        .attachments_stale = true;
    let before = ctx.fbo_hydrate_copies;
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before + 1,
        "full color clear skips litTex hydration but hydrates the shared depth"
    );
    let depth_value = ctx
        .framebuffers
        .get(&lit_fbo)
        .expect("lit")
        .target
        .depth
        .as_ref()
        .expect("depth plane")[0];
    assert!(close(depth_value, 0.25), "shared depth was hydrated");

    // Negative control: a scissored clear hydrates the color plane too.
    ctx.sync_framebuffer(lit_fbo);
    ctx.framebuffers
        .get_mut(&lit_fbo)
        .expect("lit")
        .attachments_stale = true;
    ctx.enable(constants::SCISSOR_TEST);
    ctx.scissor(0, 0, 4, 4);
    let before = ctx.fbo_hydrate_copies;
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.disable(constants::SCISSOR_TEST);
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before + 2,
        "scissored clear hydrates both planes"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn cubemap_face_switch_syncs_only_changed_face_and_keeps_depth_dirty() {
    let mut ctx = context(GlApi::WebGl2);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    let faces = [
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_X,
    ];
    for face in faces {
        ctx.tex_image_2d(
            face,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
    }
    for face in [
        constants::TEXTURE_CUBE_MAP_POSITIVE_Y,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_Y,
        constants::TEXTURE_CUBE_MAP_POSITIVE_Z,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_Z,
    ] {
        ctx.tex_image_2d(
            face,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
    }
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(constants::RENDERBUFFER, constants::DEPTH_COMPONENT24, 8, 8);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        cube,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let prog = solid_program(&mut ctx, 0.0, 1.0, 0.0, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.depth_mask(true);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear_depth(1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        ctx.framebuffers.get(&fbo).expect("fbo").fbo_dirty_mask,
        1 | FBO_DEPTH_DIRTY_BIT
    );
    let builds = ctx.fbo_target_builds;
    // Switching faces syncs only the replaced face; depth stays dirty in the target.
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_CUBE_MAP_NEGATIVE_X,
        cube,
        0,
    );
    assert_eq!(ctx.fbo_sync_color_uploads, 1);
    assert_eq!(ctx.fbo_sync_depth_uploads, 0);
    assert_eq!(ctx.fbo_target_builds, builds);
    assert_eq!(
        ctx.framebuffers.get(&fbo).expect("fbo").fbo_dirty_mask,
        FBO_DEPTH_DIRTY_BIT
    );
    let old_face = ctx
        .textures
        .get(&cube)
        .and_then(|tex| tex.copy_rgba8(0, 0))
        .expect("face readback");
    assert_eq!(&old_face.2[0..4], &[0, 255, 0, 255]);

    // Negative control: a full sync flushes the preserved depth plane.
    ctx.sync_framebuffer(fbo);
    assert_eq!(ctx.fbo_sync_color_uploads, 1);
    assert_eq!(ctx.fbo_sync_depth_uploads, 1);
    let rb = ctx.renderbuffers.get(&depth).expect("depth rb");
    assert!(!rb.zeroed);
    assert!(close(
        f32::from_le_bytes([rb.data[0], rb.data[1], rb.data[2], rb.data[3]]),
        0.5
    ));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn shared_texture_sync_discards_older_dirty_plane() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let fbo_a = fbo_test_target(&mut ctx, &[tex]);
    let fbo_b = fbo_test_target(&mut ctx, &[tex]);
    let red = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    let green = solid_program(&mut ctx, 0.0, 1.0, 0.0, 1.0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.disable(constants::DEPTH_TEST);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    ctx.use_program(red);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_b);
    ctx.use_program(green);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo_b);
    let a = ctx.framebuffers.get(&fbo_a).expect("fbo a");
    assert!(a.attachments_stale);
    assert_eq!(a.fbo_dirty_mask & 1, 0, "older shared dirty bit is dropped");
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    assert_eq!(ctx.read_pixels(0, 0, 1, 1), vec![0, 255, 0, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn refresh_preserves_dirty_planes_and_hydrates_clean_ones() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = fbo_test_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE);
    let fbo = fbo_test_target(&mut ctx, &[tex]);
    let red = solid_program(&mut ctx, 1.0, 0.0, 0.0, 1.0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.disable(constants::DEPTH_TEST);
    ctx.use_program(red);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let before = ctx.fbo_hydrate_copies;
    ctx.framebuffers
        .get_mut(&fbo)
        .expect("fbo")
        .attachments_stale = true;
    ctx.ensure_fbo_hydrated(fbo);
    assert_eq!(
        ctx.fbo_hydrate_copies, before,
        "a dirty plane holds newer pixels than its attachment"
    );
    assert_ne!(
        ctx.framebuffers.get(&fbo).expect("fbo").fbo_dirty_mask & 1,
        0
    );
    ctx.sync_framebuffer(fbo);
    assert_eq!(ctx.fbo_sync_color_uploads, 1);
    let pixels = ctx
        .textures
        .get(&tex)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("texture readback");
    assert_eq!(&pixels.2[0..4], &[255, 0, 0, 255]);

    // Negative control: a clean stale plane hydrates from its attachment.
    ctx.framebuffers
        .get_mut(&fbo)
        .expect("fbo")
        .attachments_stale = true;
    let before = ctx.fbo_hydrate_copies;
    ctx.ensure_fbo_hydrated(fbo);
    assert_eq!(ctx.fbo_hydrate_copies, before + 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn bloom_chain_has_no_redundant_uploads_or_hydration() {
    let mut ctx = context(GlApi::WebGl2);
    enable_test_extensions(&mut ctx);
    let textures: Vec<u32> = (0..7)
        .map(|_| fbo_test_texture(&mut ctx, constants::RGBA16F, constants::HALF_FLOAT))
        .collect();
    let fbos: Vec<u32> = textures
        .iter()
        .map(|&tex| fbo_test_target(&mut ctx, &[tex]))
        .collect();
    let sample_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             out vec4 c;\nvoid main(){c=texture(t0,vec2(0.5));}",
    );
    let st0 = ctx.get_uniform_location(sample_prog, "t0");
    ctx.use_program(sample_prog);
    ctx.uniform1i(st0, 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    let draw_sample = |ctx: &mut GlContext, tex: u32| {
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    };
    let bloom_frame = |ctx: &mut GlContext| {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[0]);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        for i in 1..7 {
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[i]);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            draw_sample(ctx, textures[i - 1]);
        }
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        draw_sample(ctx, textures[6]);
    };
    for _ in 0..2 {
        let before = (
            ctx.fbo_hydrate_copies,
            ctx.fbo_sync_color_uploads,
            ctx.fbo_target_builds,
        );
        bloom_frame(&mut ctx);
        assert_eq!(ctx.fbo_hydrate_copies, before.0);
        assert_eq!(ctx.fbo_sync_color_uploads, before.1 + 7);
        assert_eq!(ctx.fbo_target_builds, before.2);
    }
    // Sampling an already-synced attachment uploads nothing.
    let uploads = ctx.fbo_sync_color_uploads;
    draw_sample(&mut ctx, textures[6]);
    assert_eq!(ctx.fbo_sync_color_uploads, uploads);
    // Negative control: modifying one target uploads only that attachment.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[3]);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    draw_sample(&mut ctx, textures[3]);
    assert_eq!(ctx.fbo_sync_color_uploads, uploads + 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Deferred spotlights at 640x480: both targets stay retained under the 32 MiB cap,
/// shared depth copies once per frame from the g-buffer target, and depthRb stays clean.
#[test]
fn deferred_spotlights_sized_frame_copies_depth_once_without_eviction() {
    const W: u32 = 640;
    const H: u32 = 480;
    const MIB: usize = 1024 * 1024;
    let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 64 * MIB);
    enable_test_extensions(&mut ctx);
    let albedo = sized_fbo_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE, W, H);
    let normal = sized_fbo_texture(&mut ctx, constants::RGBA16F, constants::HALF_FLOAT, W, H);
    let lit = sized_fbo_texture(&mut ctx, constants::RGBA8, constants::UNSIGNED_BYTE, W, H);
    let depth = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(constants::RENDERBUFFER, depth);
    ctx.renderbuffer_storage(
        constants::RENDERBUFFER,
        constants::DEPTH_COMPONENT24,
        W as i32,
        H as i32,
    );
    let g_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, g_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        albedo,
        0,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT1,
        constants::TEXTURE_2D,
        normal,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    let lit_fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, lit_fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        lit,
        0,
    );
    ctx.framebuffer_renderbuffer(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::RENDERBUFFER,
        depth,
    );
    let g_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nlayout(location=0) out vec4 c0;\n\
             layout(location=1) out vec4 c1;\nvoid main(){c0=vec4(1.0,0.0,0.0,1.0);\
             c1=vec4(0.0,1.0,0.0,1.0);}",
    );
    let light_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             uniform sampler2D t1;\nout vec4 c;\n\
             void main(){c=texture(t0,vec2(0.5))+texture(t1,vec2(0.5));}",
    );
    let t0 = ctx.get_uniform_location(light_prog, "t0");
    let t1 = ctx.get_uniform_location(light_prog, "t1");
    ctx.use_program(light_prog);
    ctx.uniform1i(t0, 0);
    ctx.uniform1i(t1, 1);
    let copy_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             out vec4 c;\nvoid main(){c=texture(t0,vec2(0.5));}",
    );
    let ct0 = ctx.get_uniform_location(copy_prog, "t0");
    ctx.use_program(copy_prog);
    ctx.uniform1i(ct0, 0);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, W as i32, H as i32);
    let frame = |ctx: &mut GlContext, depth_clear: f32| {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, g_fbo);
        ctx.enable(constants::DEPTH_TEST);
        ctx.depth_func(constants::LESS);
        ctx.depth_mask(true);
        ctx.color_mask(true, true, true, true);
        ctx.clear_color(0.0, 0.0, 0.0, 0.0);
        ctx.clear_depth(depth_clear);
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.depth_mask(false);
        ctx.use_program(g_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, lit_fbo);
        ctx.depth_mask(false);
        ctx.depth_func(constants::GREATER);
        ctx.clear_color(0.03, 0.04, 0.07, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, albedo);
        ctx.active_texture(constants::TEXTURE1);
        ctx.bind_texture(constants::TEXTURE_2D, normal);
        ctx.use_program(light_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);

        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.disable(constants::DEPTH_TEST);
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, lit);
        ctx.use_program(copy_prog);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    };
    let before = (
        ctx.fbo_hydrate_copies,
        ctx.fbo_sync_color_uploads,
        ctx.fbo_sync_depth_uploads,
        ctx.fbo_target_builds,
        ctx.fbo_target_evictions,
    );
    frame(&mut ctx, 0.5);
    assert!(close(
        ctx.framebuffers
            .get(&lit_fbo)
            .expect("lit")
            .target
            .depth
            .as_ref()
            .expect("depth")[0],
        0.5
    ));
    frame(&mut ctx, 0.25);
    assert!(close(
        ctx.framebuffers
            .get(&lit_fbo)
            .expect("lit")
            .target
            .depth
            .as_ref()
            .expect("depth")[0],
        0.25
    ));
    assert_eq!(
        ctx.fbo_hydrate_copies,
        before.0 + 2,
        "one direct depth copy per frame"
    );
    assert_eq!(ctx.fbo_sync_color_uploads, before.1 + 6);
    assert_eq!(ctx.fbo_sync_depth_uploads, before.2);
    assert_eq!(ctx.fbo_target_builds, before.3);
    assert_eq!(ctx.fbo_target_evictions, before.4);
    let g_bytes = ctx.framebuffers.get(&g_fbo).expect("g").target.byte_size();
    let lit_bytes = ctx
        .framebuffers
        .get(&lit_fbo)
        .expect("lit")
        .target
        .byte_size();
    assert_eq!(g_bytes, (W * H) as usize * (4 + 8 + 4));
    assert_eq!(lit_bytes, (W * H) as usize * (4 + 4));
    assert!(ctx.framebuffers.get(&g_fbo).expect("g").target.byte_size() > 0);
    assert!(!ctx.framebuffers.get(&g_fbo).expect("g").target_evicted);
    assert!(!ctx.framebuffers.get(&lit_fbo).expect("lit").target_evicted);
    assert!(ctx.renderbuffers.get(&depth).expect("depth rb").zeroed);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Unreal bloom's 800x600 scene plus mip targets (~11 MB at 8 B/px) stay retained without
/// eviction, hydration copies, or redundant uploads across repeated frames.
#[test]
fn bloom_chain_at_scene_sizes_retains_targets_without_hydration() {
    const MIB: usize = 1024 * 1024;
    let mut ctx = make_context(8, 8, GlApi::WebGl2, false, true, 64 * MIB);
    enable_test_extensions(&mut ctx);
    let sizes = [
        (800u32, 600u32),
        (400, 300),
        (400, 300),
        (400, 300),
        (200, 150),
        (200, 150),
        (800, 600),
    ];
    let mut textures = Vec::new();
    let mut fbos = Vec::new();
    for &(width, height) in &sizes {
        let tex = sized_fbo_texture(
            &mut ctx,
            constants::RGBA16F,
            constants::HALF_FLOAT,
            width,
            height,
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
        textures.push(tex);
        fbos.push(fbo);
    }
    let solid = solid_program(&mut ctx, 0.2, 0.4, 0.8, 1.0);
    let sample_prog = link(
        &mut ctx,
        FBO_TEST_VS,
        "#version 300 es\nprecision highp float;\nuniform sampler2D t0;\n\
             out vec4 c;\nvoid main(){c=texture(t0,vec2(0.5));}",
    );
    let st0 = ctx.get_uniform_location(sample_prog, "t0");
    ctx.use_program(sample_prog);
    ctx.uniform1i(st0, 0);
    covering_triangle(&mut ctx);
    let draw_sample = |ctx: &mut GlContext, tex: u32| {
        ctx.active_texture(constants::TEXTURE0);
        ctx.bind_texture(constants::TEXTURE_2D, tex);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    };
    let bloom_frame = |ctx: &mut GlContext| {
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[0]);
        ctx.viewport(0, 0, 800, 600);
        ctx.clear_color(0.02, 0.03, 0.06, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.use_program(solid);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        for (index, &(width, height)) in sizes.iter().enumerate().skip(1) {
            ctx.bind_framebuffer(constants::FRAMEBUFFER, fbos[index]);
            ctx.viewport(0, 0, width as i32, height as i32);
            ctx.clear_color(0.0, 0.0, 0.0, 0.0);
            ctx.clear(constants::COLOR_BUFFER_BIT);
            ctx.use_program(sample_prog);
            draw_sample(ctx, textures[index - 1]);
            if index == 6 {
                draw_sample(ctx, textures[0]);
            }
        }
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.viewport(0, 0, 8, 8);
        ctx.use_program(sample_prog);
        draw_sample(ctx, textures[6]);
    };
    let retained: usize = ctx
        .framebuffers
        .values()
        .map(|fbo| fbo.target.byte_size())
        .sum();
    assert_eq!(retained, 11_040_000);
    for _ in 0..2 {
        let before = (
            ctx.fbo_hydrate_copies,
            ctx.fbo_sync_color_uploads,
            ctx.fbo_sync_depth_uploads,
            ctx.fbo_target_builds,
            ctx.fbo_target_evictions,
        );
        bloom_frame(&mut ctx);
        assert_eq!(ctx.fbo_hydrate_copies, before.0);
        assert_eq!(ctx.fbo_sync_color_uploads, before.1 + 7);
        assert_eq!(ctx.fbo_sync_depth_uploads, before.2);
        assert_eq!(ctx.fbo_target_builds, before.3);
        assert_eq!(ctx.fbo_target_evictions, before.4);
        assert!(ctx.framebuffers.values().all(|fbo| !fbo.target_evicted));
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
    assert_eq!(
        ctx.framebuffers
            .values()
            .map(|fbo| fbo.target.byte_size())
            .sum::<usize>(),
        11_040_000
    );
}
