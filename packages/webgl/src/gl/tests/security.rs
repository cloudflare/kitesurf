// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hostile pages: each input must fail as a GL error, never as a trap that ends the instance.

use super::*;

const ESSL300: &str = "#version 300 es\nprecision highp float;\nout vec4 color;\n";

fn compile(src: &str) -> (bool, String) {
    let mut ctx = context(GlApi::WebGl2);
    let shader = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(shader, src);
    let compiled = ctx.compile_shader(shader);
    (compiled, ctx.get_shader_info_log(shader).to_string())
}

fn assert_rejected(src: &str, reason: &str) {
    let (compiled, log) = compile(src);
    assert!(!compiled, "the source must be rejected");
    assert!(log.contains(reason), "{log}");
}

fn assert_compiles(src: &str) {
    let (compiled, log) = compile(src);
    assert!(compiled, "{log}");
}

fn if_source(operators: usize) -> String {
    let chain = "!".repeat(operators);
    format!("{ESSL300}#if {chain}1\n#endif\nvoid main() {{ color = vec4(1.0); }}\n")
}

fn macro_source(calls: usize) -> String {
    let (open, close) = ("I(".repeat(calls), ")".repeat(calls));
    format!("{ESSL300}#define I(x) x\nvoid main() {{ color = vec4({open}1.0{close}); }}\n")
}

fn struct_source(levels: usize) -> String {
    let mut src = format!("{ESSL300}struct S0 {{ float x; }};\n");
    for level in 1..levels {
        src.push_str(&format!("struct S{level} {{ S{} f; }};\n", level - 1));
    }
    let last = levels - 1;
    src.push_str(&format!(
        "void main() {{ S{last} a; S{last} b; a = b; color = vec4(1.0); }}\n"
    ));
    src
}

#[test]
fn long_if_operator_chain_is_rejected() {
    assert_compiles(&if_source(64));
    assert_rejected(&if_source(240_000), "too deeply");
}

#[test]
fn deep_macro_arguments_are_rejected() {
    assert_compiles(&macro_source(24));
    assert_rejected(&macro_source(300), "nest deeper");
    assert_rejected(&macro_source(60_000), "nest deeper");
}

#[test]
fn deep_struct_chain_is_rejected() {
    assert_compiles(&struct_source(8));
    assert_rejected(&struct_source(34_000), "nesting depth");
}

#[test]
fn deleted_objects_do_not_keep_their_full_size() {
    let mut ctx = context(GlApi::WebGl2);
    let baseline = ctx.memory_used_bytes();
    for _ in 0..100_000 {
        let vao = ctx.create_vertex_array();
        assert_ne!(vao, 0);
        ctx.delete_vertex_array(vao);
    }
    assert_eq!(ctx.memory_used_bytes(), baseline);
    let slab = ctx.vaos.slab_bytes();
    assert!(slab <= 2 * 1024 * 1024, "{slab} bytes for no live objects");
}

#[test]
fn rebinding_a_feedback_slot_frees_the_deleted_buffer_it_held() {
    let mut ctx = context(GlApi::WebGl2);
    let target = constants::TRANSFORM_FEEDBACK_BUFFER;
    let held_by_slot = |ctx: &mut GlContext| {
        let feedback = ctx.create_transform_feedback();
        let buffer = ctx.create_buffer();
        ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, feedback);
        ctx.bind_buffer_base(target, 0, buffer);
        ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
        ctx.delete_buffer(buffer);
        ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, feedback);
        assert!(ctx.buffers.contains_key(&buffer));
        buffer
    };

    let cleared = held_by_slot(&mut ctx);
    ctx.bind_buffer_base(target, 0, 0);
    assert!(!ctx.buffers.contains_key(&cleared));

    let replaced = held_by_slot(&mut ctx);
    let live = ctx.create_buffer();
    ctx.bind_buffer_base(target, 0, live);
    assert!(!ctx.buffers.contains_key(&replaced));
    assert!(ctx.buffers.contains_key(&live));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

fn upload_array_layers(ctx: &mut GlContext, texture: u32, layers: i32) {
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, texture);
    ctx.tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::RGBA8,
        128,
        128,
        layers,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
}

#[test]
fn framebuffer_sync_does_not_regrow_a_shallower_level() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    upload_array_layers(&mut ctx, texture, 64);
    let framebuffer = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, framebuffer);
    ctx.framebuffer_texture_layer(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        texture,
        0,
        63,
    );
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);

    upload_array_layers(&mut ctx, texture, 1);
    ctx.delete_framebuffer(framebuffer);

    let level = ctx.textures.get(&texture).map(|t| t.level_depth(0, 0));
    assert_eq!(level, Some(1));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn nan_depth_uploads_store_what_the_budget_charged() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    let nan = f32::NAN.to_ne_bytes().repeat(16 * 16);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT32F,
        16,
        16,
        constants::DEPTH_COMPONENT,
        constants::FLOAT,
        Some(&nan),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let stored = ctx.textures.get(&texture).map(|t| t.byte_size());
    assert_eq!(stored, Some(16 * 16 * 4));
}

/// Links a program whose attribute 0 already holds one full-screen triangle.
fn full_screen_program(ctx: &mut GlContext, vs: &str, fs: &str) -> u32 {
    let program = ctx.create_program();
    for (stage, src) in [
        (constants::VERTEX_SHADER, vs),
        (constants::FRAGMENT_SHADER, fs),
    ] {
        let shader = ctx.create_shader(stage);
        ctx.shader_source(shader, src);
        assert!(
            ctx.compile_shader(shader),
            "{}",
            ctx.get_shader_info_log(shader)
        );
        ctx.attach_shader(program, shader);
    }
    assert!(
        ctx.link_program(program),
        "{}",
        ctx.get_program_info_log(program)
    );
    ctx.use_program(program);
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    let corners: Vec<u8> = [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &corners);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 0, 0);
    ctx.enable_vertex_attrib_array(0);
    program
}

fn draw_pixel(ctx: &mut GlContext) -> Vec<u8> {
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let pixel = ctx.read_pixels(0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    pixel
}

#[test]
fn an_unwritten_out_parameter_does_not_show_the_previous_draw() {
    let mut ctx = context(GlApi::WebGl1);
    let program = full_screen_program(
        &mut ctx,
        "attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }",
        "precision highp float; uniform float u;
        void f(out vec4 c, float k) { if (k > 0.5) { c = vec4(k); } }
        void main() { vec4 v = vec4(0.0); f(v, u); gl_FragColor = v; }",
    );
    let location = ctx.get_uniform_location(program, "u");
    ctx.uniform1f(location, 1.0);
    assert_eq!(draw_pixel(&mut ctx), [255; 4]);
    ctx.uniform1f(location, 0.0);
    assert_eq!(draw_pixel(&mut ctx), [0; 4]);
}

#[test]
fn a_depth_range_change_reaches_the_vertex_shader() {
    let mut ctx = context(GlApi::WebGl1);
    full_screen_program(
        &mut ctx,
        "attribute vec2 p; varying float far;
        void main() { far = gl_DepthRange.far; gl_Position = vec4(p, 0.0, 1.0); }",
        "precision highp float; varying float far;
        void main() { gl_FragColor = vec4(far, 0.0, 0.0, 1.0); }",
    );
    // Repeated draws let the vertex output cache fill.
    for _ in 0..3 {
        assert_eq!(draw_pixel(&mut ctx), [255, 0, 0, 255]);
    }
    ctx.depth_range(0.0, 0.0);
    assert_eq!(draw_pixel(&mut ctx), [0, 0, 0, 255]);
}

#[test]
fn a_restored_context_holds_no_object_from_before_the_loss() {
    let mut ctx = context(GlApi::WebGl2);
    let baseline = ctx.memory_used_bytes();
    let old = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, old);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[1; 4096]);
    ctx.force_context_loss();
    ctx.restore_context();
    assert!(!ctx.is_context_lost());
    assert_eq!(ctx.memory_used_bytes(), baseline);
    assert_ne!(ctx.create_buffer(), old, "an id names one object only");
}

#[test]
fn a_sampler_index_past_the_array_is_rejected() {
    let source = |index: &str| {
        format!(
            "precision highp float; uniform sampler2D s[2];
            void main() {{ gl_FragColor = texture2D(s[{index}], vec2(0.0)); }}"
        )
    };
    assert_compiles(&source("1"));
    assert_rejected(&source("2"), "s");
    assert_rejected(&source("4294967296.0"), "s");
}

#[test]
fn macro_replacements_share_one_budget_per_source() {
    let source = |uses: usize| {
        let body = "1+".repeat(5_000);
        let lines = "#if A\n#endif\n".repeat(uses);
        format!("#define A {body}1\n{lines}void main() {{}}\n")
    };
    assert_compiles(&source(1));
    assert_rejected(&source(60), "macros expand to more than");
}

#[test]
fn a_readback_succeeds_when_the_context_has_no_memory_left() {
    let mut ctx = context(GlApi::WebGl1);
    let (format, ty) = (constants::RGBA, constants::UNSIGNED_BYTE);
    ctx.set_memory_limit(ctx.memory_used_bytes());
    let mut runs = Vec::new();
    let mut read = |ctx: &mut GlContext, x, len| {
        runs.clear();
        let mut write = |at, row: &[u8]| runs.push((at, row.len()));
        let written = ctx.read_pixels_rows(x, 0, 4, 2, format, ty, len, &mut write);
        (written, runs.clone(), ctx.get_error())
    };
    assert_eq!(
        read(&mut ctx, 0, 32),
        (32, vec![(0, 32)], constants::NO_ERROR)
    );
    // Two columns lie outside the framebuffer, so their bytes are never written.
    let clipped = vec![(8, 8), (24, 8)];
    assert_eq!(read(&mut ctx, -2, 32), (32, clipped, constants::NO_ERROR));
    assert_eq!(
        read(&mut ctx, 0, 31),
        (0, vec![], constants::INVALID_OPERATION)
    );
}
