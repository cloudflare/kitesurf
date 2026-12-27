// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Release-mode throughput benchmark: `cargo run --release --example bench`.
//! Each workload owns one context per resolution, warms up two frames and then times ten.
//! `Mfrag/s` assumes every viewport pixel is shaded, so it is an upper bound on fill rate.

use std::time::Instant;

use kitesurf_webgl::gl::{constants as gl, ContextConfig, GlContext};
use kitesurf_webgl::shader::ir::GlApi;

const WARMUP_FRAMES: usize = 2;
const TIMED_FRAMES: usize = 10;
const RESOLUTIONS: [(u32, u32); 3] = [(400, 300), (800, 600), (1280, 720)];

struct Row {
    workload: &'static str,
    width: u32,
    height: u32,
    triangles: usize,
    ms_per_frame: f64,
    memory: usize,
}

fn context(width: u32, height: u32, api: GlApi, depth: bool, stencil: bool) -> GlContext {
    GlContext::new(ContextConfig {
        width,
        height,
        api,
        depth,
        stencil,
        alpha: true,
        premultiplied_alpha: false,
        ..ContextConfig::default()
    })
    .expect("create GL context")
}

fn link(ctx: &mut GlContext, vs_src: &str, fs_src: &str) -> u32 {
    let vs = ctx.create_shader(gl::VERTEX_SHADER);
    ctx.shader_source(vs, vs_src);
    assert!(
        ctx.compile_shader(vs),
        "vertex shader: {}",
        ctx.get_shader_info_log(vs)
    );
    let fs = ctx.create_shader(gl::FRAGMENT_SHADER);
    ctx.shader_source(fs, fs_src);
    assert!(
        ctx.compile_shader(fs),
        "fragment shader: {}",
        ctx.get_shader_info_log(fs)
    );
    let program = ctx.create_program();
    ctx.attach_shader(program, vs);
    ctx.attach_shader(program, fs);
    assert!(
        ctx.link_program(program),
        "link: {}",
        ctx.get_program_info_log(program)
    );
    program
}

fn uniform(ctx: &GlContext, program: u32, name: &str) -> i32 {
    let location = ctx.get_uniform_location(program, name);
    assert!(location >= 0, "missing uniform {name}");
    location
}

fn attrib(ctx: &GlContext, program: u32, name: &str) -> u32 {
    let location = ctx.get_attrib_location(program, name);
    assert!(location >= 0, "missing attribute {name}");
    location as u32
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn upload(ctx: &mut GlContext, target: u32, values: &[f32]) -> u32 {
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(target, buffer);
    ctx.buffer_data(target, &f32_bytes(values));
    buffer
}

fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for (column, chunk) in out.chunks_exact_mut(4).enumerate() {
        for (row, slot) in chunk.iter_mut().enumerate() {
            *slot = (0..4).map(|k| a[k * 4 + row] * b[column * 4 + k]).sum();
        }
    }
    out
}

fn translation(x: f32, y: f32, z: f32) -> [f32; 16] {
    let mut m = [0.0f32; 16];
    m[0] = 1.0;
    m[5] = 1.0;
    m[10] = 1.0;
    m[15] = 1.0;
    m[12] = x;
    m[13] = y;
    m[14] = z;
    m
}

fn rotation_x(angle: f32) -> [f32; 16] {
    let (sin, cos) = angle.sin_cos();
    let mut m = translation(0.0, 0.0, 0.0);
    m[5] = cos;
    m[6] = sin;
    m[9] = -sin;
    m[10] = cos;
    m
}

fn perspective(fovy_radians: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / (fovy_radians * 0.5).tan();
    let mut m = [0.0f32; 16];
    m[0] = f / aspect;
    m[5] = f;
    m[10] = (far + near) / (near - far);
    m[11] = -1.0;
    m[14] = 2.0 * far * near / (near - far);
    m
}

fn measure(
    workload: &'static str,
    triangles: usize,
    ctx: &mut GlContext,
    mut render: impl FnMut(&mut GlContext),
) -> Row {
    let (width, height) = ctx.dimensions();
    for _ in 0..WARMUP_FRAMES {
        render(ctx);
    }
    let start = Instant::now();
    for _ in 0..TIMED_FRAMES {
        render(ctx);
    }
    let elapsed = start.elapsed().as_secs_f64();
    Row {
        workload,
        width,
        height,
        triangles,
        ms_per_frame: elapsed * 1000.0 / TIMED_FRAMES as f64,
        memory: ctx.memory_used_bytes(),
    }
}

// ---------------------------------------------------------------------------------------------
// Workload 1: 2,048-triangle torus with a three-light Blinn-Phong shader, depth and culling
// ---------------------------------------------------------------------------------------------

const TORUS_VS: &str = r#"
precision highp float;
attribute vec3 a_pos;
attribute vec3 a_normal;
uniform mat4 u_mvp;
uniform mat3 u_normal_mat;
varying vec3 v_world;
varying vec3 v_normal;

void main() {
    v_world = a_pos;
    v_normal = u_normal_mat * a_normal;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}
"#;

const TORUS_FS: &str = r#"
precision mediump float;
varying vec3 v_world;
varying vec3 v_normal;
uniform vec3 u_base;
uniform float u_shininess;
uniform vec3 u_light_pos[3];
uniform vec3 u_light_color[3];

void main() {
    vec3 n = normalize(v_normal);
    vec3 view_dir = normalize(vec3(0.0, 0.0, 4.5) - v_world);
    vec3 color = u_base * 0.12;
    for (int i = 0; i < 3; i++) {
        vec3 l = normalize(u_light_pos[i] - v_world);
        float diffuse = max(dot(n, l), 0.0);
        vec3 half_vec = normalize(l + view_dir);
        float spec = pow(max(dot(n, half_vec), 0.0), u_shininess);
        color += u_light_color[i] * (u_base * diffuse + vec3(spec * 0.6));
    }
    gl_FragColor = vec4(color, 1.0);
}
"#;

fn torus_mesh(major: u32, minor: u32, big_r: f32, small_r: f32) -> (Vec<f32>, Vec<u16>) {
    let tau = std::f32::consts::TAU;
    let mut vertices = Vec::with_capacity((major * minor * 6) as usize);
    for i in 0..major {
        let u = i as f32 / major as f32 * tau;
        let (sin_u, cos_u) = u.sin_cos();
        for j in 0..minor {
            let v = j as f32 / minor as f32 * tau;
            let (sin_v, cos_v) = v.sin_cos();
            let ring = big_r + small_r * cos_v;
            vertices.extend_from_slice(&[ring * cos_u, ring * sin_u, small_r * sin_v]);
            vertices.extend_from_slice(&[cos_v * cos_u, cos_v * sin_u, sin_v]);
        }
    }
    let mut indices = Vec::with_capacity((major * minor * 6) as usize);
    for i in 0..major {
        for j in 0..minor {
            let next_i = (i + 1) % major;
            let next_j = (j + 1) % minor;
            let a = (i * minor + j) as u16;
            let b = (next_i * minor + j) as u16;
            let c = (i * minor + next_j) as u16;
            let d = (next_i * minor + next_j) as u16;
            indices.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    (vertices, indices)
}

fn bench_torus(width: u32, height: u32) -> Row {
    let mut ctx = context(width, height, GlApi::WebGl1, true, false);
    // 32 x 32 segments is exactly 2,048 triangles.
    let (vertices, indices) = torus_mesh(32, 32, 1.0, 0.42);
    let program = link(&mut ctx, TORUS_VS, TORUS_FS);
    ctx.use_program(program);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = upload(&mut ctx, gl::ARRAY_BUFFER, &vertices);
    let position = attrib(&ctx, program, "a_pos");
    let normal = attrib(&ctx, program, "a_normal");
    ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
    ctx.vertex_attrib_pointer(position, 3, gl::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(position);
    ctx.vertex_attrib_pointer(normal, 3, gl::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(normal);
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(
        gl::ELEMENT_ARRAY_BUFFER,
        &indices
            .iter()
            .flat_map(|index| index.to_le_bytes())
            .collect::<Vec<u8>>(),
    );

    let model = rotation_x(28f32.to_radians());
    let view = translation(0.0, 0.0, -4.2);
    let projection = perspective(45f32.to_radians(), width as f32 / height as f32, 0.5, 20.0);
    let mvp = mat4_mul(&projection, &mat4_mul(&view, &model));
    let normal_mat = [
        model[0], model[1], model[2], model[4], model[5], model[6], model[8], model[9], model[10],
    ];
    ctx.uniform_matrix4fv(uniform(&ctx, program, "u_mvp"), false, &mvp);
    ctx.uniform_matrix3fv(uniform(&ctx, program, "u_normal_mat"), false, &normal_mat);
    ctx.uniform3f(uniform(&ctx, program, "u_base"), 0.35, 0.45, 0.85);
    ctx.uniform1f(uniform(&ctx, program, "u_shininess"), 32.0);
    ctx.uniform3fv(
        uniform(&ctx, program, "u_light_pos"),
        &[2.5, 2.0, 3.0, -3.0, 1.0, 2.0, 0.0, -3.0, 1.5],
    );
    ctx.uniform3fv(
        uniform(&ctx, program, "u_light_color"),
        &[1.0, 0.95, 0.9, 0.3, 0.6, 1.0, 1.0, 0.4, 0.2],
    );

    ctx.enable(gl::DEPTH_TEST);
    ctx.enable(gl::CULL_FACE);
    ctx.cull_face(gl::BACK);
    ctx.clear_color(0.04, 0.05, 0.08, 1.0);
    let count = indices.len() as i32;
    measure(
        "3D lit torus (Blinn-Phong x3)",
        indices.len() / 3,
        &mut ctx,
        |ctx| {
            ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
            ctx.draw_elements(gl::TRIANGLES, count, gl::UNSIGNED_SHORT, 0);
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Workload 2: MapLibre-style tile, 1,000 small triangles clipped by a stencil mask
// ---------------------------------------------------------------------------------------------

const FILL_VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

const MASK_FS: &str = r#"
precision mediump float;
void main() { gl_FragColor = vec4(0.0, 0.0, 0.0, 0.0); }
"#;

// `gl_FragColor` lowers to ReturnVec4, which the trivial-fragment classifier treats as control
// flow, so the fast uniform-color path needs the `gl_FragData[0]` store form.
const FILL_FS: &str = r#"
precision mediump float;
uniform vec4 u_color;
void main() { gl_FragData[0] = u_color; }
"#;

/// 500 grid quads = 1,000 triangles spread across the tile.
fn tile_triangles() -> Vec<f32> {
    const COLUMNS: u32 = 25;
    const ROWS: u32 = 20;
    let mut vertices = Vec::with_capacity((COLUMNS * ROWS * 12) as usize);
    for row in 0..ROWS {
        let y0 = -0.7 + 1.4 * row as f32 / ROWS as f32;
        let y1 = -0.7 + 1.4 * (row + 1) as f32 / ROWS as f32;
        for column in 0..COLUMNS {
            let x0 = -0.7 + 1.4 * column as f32 / COLUMNS as f32;
            let x1 = -0.7 + 1.4 * (column + 1) as f32 / COLUMNS as f32;
            vertices.extend_from_slice(&[x0, y0, x1, y0, x1, y1, x0, y0, x1, y1, x0, y1]);
        }
    }
    vertices
}

fn bench_tile(width: u32, height: u32) -> Row {
    let mut ctx = context(width, height, GlApi::WebGl1, false, true);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let mask = upload(
        &mut ctx,
        gl::ARRAY_BUFFER,
        &[
            -0.75, -0.75, 0.75, -0.75, -0.75, 0.75, -0.75, 0.75, 0.75, -0.75, 0.75, 0.75,
        ],
    );
    let triangles = tile_triangles();
    let tile = upload(&mut ctx, gl::ARRAY_BUFFER, &triangles);

    let mask_program = link(&mut ctx, FILL_VS, MASK_FS);
    let fill_program = link(&mut ctx, FILL_VS, FILL_FS);
    let position = attrib(&ctx, fill_program, "a_pos");
    ctx.bind_buffer(gl::ARRAY_BUFFER, tile);
    ctx.vertex_attrib_pointer(position, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(position);
    ctx.uniform4f(uniform(&ctx, fill_program, "u_color"), 0.1, 0.6, 0.9, 1.0);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.stencil_mask(0xFF);
    ctx.enable(gl::STENCIL_TEST);
    ctx.stencil_op(gl::KEEP, gl::KEEP, gl::REPLACE);
    let vertex_count = (triangles.len() / 2) as i32;
    measure(
        "MapLibre tile (stencil clip + fill)",
        1000,
        &mut ctx,
        |ctx| {
            ctx.clear(gl::COLOR_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
            // Pass 1: stencil-only mask.
            ctx.use_program(mask_program);
            ctx.color_mask(false, false, false, false);
            ctx.stencil_func(gl::ALWAYS, 1, 0xFF);
            ctx.bind_buffer(gl::ARRAY_BUFFER, mask);
            ctx.vertex_attrib_pointer(position, 2, gl::FLOAT, false, 8, 0);
            ctx.draw_arrays(gl::TRIANGLES, 0, 6);
            // Pass 2: the 1,000 clipped fill triangles.
            ctx.color_mask(true, true, true, true);
            ctx.use_program(fill_program);
            ctx.stencil_func(gl::EQUAL, 1, 0xFF);
            ctx.stencil_op(gl::KEEP, gl::KEEP, gl::KEEP);
            ctx.bind_buffer(gl::ARRAY_BUFFER, tile);
            ctx.vertex_attrib_pointer(position, 2, gl::FLOAT, false, 8, 0);
            ctx.draw_arrays(gl::TRIANGLES, 0, vertex_count);
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Workload 3: WebGL 2, 256 instanced textured quads (512 triangles) with a UBO and mipmaps
// ---------------------------------------------------------------------------------------------

// The vertex stage reads only attributes so it stays self-contained across instances; the draw
// loop re-initializes the fragment stage per instance and that overwrites shared VM registers.
const QUAD_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_clip;
layout(location = 1) in vec2 a_offset;
layout(location = 2) in vec2 a_uv;
out vec2 v_uv;

void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_clip.xy + a_offset, a_clip.z, a_clip.w);
}
"#;

const QUAD_FS: &str = r#"#version 300 es
precision highp float;
uniform Scene { vec4 u_tint; };
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;

void main() { fragColor = texture(u_tex, v_uv) * u_tint; }
"#;

fn checkerboard(size: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let value = if (x + y) % 2 == 0 { 235u8 } else { 20u8 };
            data.extend_from_slice(&[value, value, value, 255]);
        }
    }
    data
}

fn bench_instanced(width: u32, height: u32) -> Row {
    let mut ctx = context(width, height, GlApi::WebGl2, false, false);
    let program = link(&mut ctx, QUAD_VS, QUAD_FS);
    ctx.use_program(program);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    // a_clip carries the quad corners and its clip z/w so the vertex stage needs no constants.
    const HALF: f32 = 0.05;
    upload(
        &mut ctx,
        gl::ARRAY_BUFFER,
        &[
            -HALF, -HALF, 0.0, 1.0, HALF, -HALF, 0.0, 1.0, HALF, HALF, 0.0, 1.0, -HALF, -HALF, 0.0,
            1.0, HALF, HALF, 0.0, 1.0, -HALF, HALF, 0.0, 1.0,
        ],
    );
    ctx.vertex_attrib_pointer(0, 4, gl::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut offsets = Vec::with_capacity(16 * 16 * 2);
    for row in 0..16u32 {
        for column in 0..16u32 {
            let x = (column as f32 + 0.5) / 16.0 * 2.0 - 1.0;
            let y = (row as f32 + 0.5) / 16.0 * 2.0 - 1.0;
            offsets.extend_from_slice(&[x, y]);
        }
    }
    upload(&mut ctx, gl::ARRAY_BUFFER, &offsets);
    ctx.vertex_attrib_pointer(1, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    upload(
        &mut ctx,
        gl::ARRAY_BUFFER,
        &[0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0],
    );
    ctx.vertex_attrib_pointer(2, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(2);

    let indices: Vec<u8> = (0..6u8).collect();
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(gl::ELEMENT_ARRAY_BUFFER, &indices);

    let texture = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_2D, texture);
    ctx.tex_image_2d(
        gl::TEXTURE_2D,
        0,
        gl::RGBA,
        32,
        32,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        Some(&checkerboard(32)),
    );
    ctx.tex_parameteri(
        gl::TEXTURE_2D,
        gl::TEXTURE_MIN_FILTER,
        gl::LINEAR_MIPMAP_LINEAR as i32,
    );
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
    ctx.generate_mipmap(gl::TEXTURE_2D);
    ctx.uniform1i(uniform(&ctx, program, "u_tex"), 0);

    let ubo = ctx.create_buffer();
    ctx.bind_buffer(gl::UNIFORM_BUFFER, ubo);
    ctx.buffer_data(gl::UNIFORM_BUFFER, &f32_bytes(&[1.0, 1.0, 1.0, 1.0]));
    let block = ctx.get_uniform_block_index(program, "Scene");
    assert_ne!(block, gl::INVALID_INDEX, "missing Scene uniform block");
    ctx.bind_buffer_base(gl::UNIFORM_BUFFER, 0, ubo);
    ctx.uniform_block_binding(program, block, 0);

    ctx.clear_color(0.02, 0.02, 0.03, 1.0);
    measure("WebGL2 instanced textured quads", 512, &mut ctx, |ctx| {
        ctx.clear(gl::COLOR_BUFFER_BIT);
        ctx.draw_elements_instanced(gl::TRIANGLES, 6, gl::UNSIGNED_BYTE, 0, 256);
    })
}

fn main() {
    println!(
        "kitesurf-webgl release benchmark: {WARMUP_FRAMES} warmup + {TIMED_FRAMES} timed frames per row\n"
    );
    let mut rows = Vec::new();
    for (width, height) in RESOLUTIONS {
        rows.push(bench_torus(width, height));
    }
    for (width, height) in RESOLUTIONS {
        rows.push(bench_tile(width, height));
    }
    for (width, height) in RESOLUTIONS {
        rows.push(bench_instanced(width, height));
    }

    println!(
        "{:<34} {:>10} {:>7} {:>11} {:>10} {:>12}",
        "workload", "resolution", "tris", "ms/frame", "Mfrag/s", "memory_bytes"
    );
    println!("{}", "-".repeat(88));
    for row in &rows {
        let resolution = format!("{}x{}", row.width, row.height);
        let fragments = f64::from(row.width) * f64::from(row.height) / 1_000_000.0;
        let mfrags = fragments / (row.ms_per_frame / 1000.0);
        println!(
            "{:<34} {:>10} {:>7} {:>11.3} {:>10.1} {:>12}",
            row.workload, resolution, row.triangles, row.ms_per_frame, mfrags, row.memory
        );
    }
    println!(
        "\nMfrag/s assumes every viewport pixel is shaded; memory_bytes is memory_used_bytes()."
    );
}
