// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! End-to-end scenes driven only through `GlContext`: real GLSL, interleaved VBOs, EBOs,
//! UBOs, cube maps, mipmaps, stencil clips, blending, FBOs and blits, verified per pixel.

use kitesurf_webgl::gl::{constants as gl, ContextConfig, GlContext};
use kitesurf_webgl::shader::compile_and_link;
use kitesurf_webgl::shader::ir::{GlApi, TrivialFragment};

// ---------------------------------------------------------------------------------------------
// Context, buffer and pixel helpers
// ---------------------------------------------------------------------------------------------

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

fn u16_bytes(values: &[u16]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn upload_array_buffer(ctx: &mut GlContext, values: &[f32]) -> u32 {
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(gl::ARRAY_BUFFER, buffer);
    ctx.buffer_data(gl::ARRAY_BUFFER, &f32_bytes(values));
    buffer
}

/// Top-down RGBA8 snapshot of a framebuffer.
struct Frame {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Frame {
    fn from_default(ctx: &GlContext) -> Self {
        let (width, height) = ctx.dimensions();
        Self {
            width: width as usize,
            height: height as usize,
            pixels: ctx.framebuffer_rgba8().to_vec(),
        }
    }

    /// Reads the bound read framebuffer and flips the bottom-up GL rows.
    fn read(ctx: &mut GlContext, width: usize, height: usize) -> Self {
        let raw = ctx.read_pixels(0, 0, width as i32, height as i32);
        let stride = width * 4;
        assert_eq!(raw.len(), stride * height, "short readPixels result");
        let mut pixels = vec![0u8; stride * height];
        for (row, out) in pixels.chunks_exact_mut(stride).enumerate() {
            let src = (height - 1 - row) * stride;
            out.copy_from_slice(&raw[src..src + stride]);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    fn get(&self, x: usize, y: usize) -> [u8; 4] {
        let base = (y * self.width + x) * 4;
        [
            self.pixels[base],
            self.pixels[base + 1],
            self.pixels[base + 2],
            self.pixels[base + 3],
        ]
    }

    fn lum(&self, x: usize, y: usize) -> f32 {
        luminance(self.get(x, y))
    }

    fn brightest(&self) -> (usize, usize, f32) {
        let mut best = (0, 0, -1.0);
        for y in 0..self.height {
            for x in 0..self.width {
                let value = self.lum(x, y);
                if value > best.2 {
                    best = (x, y, value);
                }
            }
        }
        best
    }

    fn count_above(&self, threshold: f32) -> usize {
        let mut count = 0;
        for y in 0..self.height {
            for x in 0..self.width {
                if self.lum(x, y) > threshold {
                    count += 1;
                }
            }
        }
        count
    }

    fn count_differing(&self, background: [u8; 4], tolerance: i32) -> usize {
        let mut count = 0;
        for y in 0..self.height {
            for x in 0..self.width {
                if differs(self.get(x, y), background, tolerance) {
                    count += 1;
                }
            }
        }
        count
    }

    /// Inclusive min/max luminance over a half-open pixel band.
    fn band(&self, x0: usize, x1: usize, y0: usize, y1: usize) -> (f32, f32) {
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for y in y0..y1 {
            for x in x0..x1 {
                let value = self.lum(x, y);
                min = min.min(value);
                max = max.max(value);
            }
        }
        (min, max)
    }
}

fn luminance([r, g, b, _]: [u8; 4]) -> f32 {
    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0
}

fn differs(a: [u8; 4], b: [u8; 4], tolerance: i32) -> bool {
    (0..4).any(|i| (i32::from(a[i]) - i32::from(b[i])).abs() > tolerance)
}

fn close(a: [u8; 4], b: [u8; 4], tolerance: i32) -> bool {
    !differs(a, b, tolerance)
}

fn rgba8(color: [f32; 4]) -> [u8; 4] {
    color.map(|channel| (channel.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
}

// ---------------------------------------------------------------------------------------------
// 4x4 matrix helpers (column-major, matching glUniformMatrix* without transpose)
// ---------------------------------------------------------------------------------------------

const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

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
    let mut m = IDENTITY;
    m[12] = x;
    m[13] = y;
    m[14] = z;
    m
}

fn rotation_z(angle: f32) -> [f32; 16] {
    let (sin, cos) = angle.sin_cos();
    let mut m = IDENTITY;
    m[0] = cos;
    m[1] = sin;
    m[4] = -sin;
    m[5] = cos;
    m
}

fn scale(x: f32, y: f32, z: f32) -> [f32; 16] {
    let mut m = IDENTITY;
    m[0] = x;
    m[5] = y;
    m[10] = z;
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

/// Inverse-transpose of a column-major 3x3, i.e. the normal matrix of `m`.
fn mat3_inverse_transpose(m: &[f32; 9]) -> [f32; 9] {
    let get = |row: usize, col: usize| m[col * 3 + row];
    let det = get(0, 0) * (get(1, 1) * get(2, 2) - get(1, 2) * get(2, 1))
        - get(0, 1) * (get(1, 0) * get(2, 2) - get(1, 2) * get(2, 0))
        + get(0, 2) * (get(1, 0) * get(2, 1) - get(1, 1) * get(2, 0));
    assert!(det.abs() > 1e-9, "normal matrix source is singular: {det}");
    let mut out = [0.0f32; 9];
    for (row, col) in (0..3).flat_map(|r| (0..3).map(move |c| (r, c))) {
        let (r0, r1) = ((row + 1) % 3, (row + 2) % 3);
        let (c0, c1) = ((col + 1) % 3, (col + 2) % 3);
        let minor = get(r0, c0) * get(r1, c1) - get(r0, c1) * get(r1, c0);
        let sign = if (row + col) % 2 == 0 { 1.0 } else { -1.0 };
        out[col * 3 + row] = sign * minor / det;
    }
    out
}

/// Upper-left 3x3 of a column-major 4x4, as a column-major 3x3.
fn mat3_of(m: &[f32; 16]) -> [f32; 9] {
    [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]]
}

/// A fullscreen quad in clip space, six vertices.
const FULLSCREEN_QUAD: [f32; 12] = [
    -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0,
];

/// A centered square tile mask in clip space (the MapLibre vector-tile clip region).
const TILE_QUAD: [f32; 12] = [
    -0.5, -0.5, 0.5, -0.5, -0.5, 0.5, -0.5, 0.5, 0.5, -0.5, 0.5, 0.5,
];

const FULLSCREEN_UV: [f32; 12] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0];

// ---------------------------------------------------------------------------------------------
// Scene 1: Blinn-Phong lit torus (WebGL 1, ESSL 1.00)
// ---------------------------------------------------------------------------------------------

const TORUS_VS: &str = r#"
precision highp float;
attribute vec3 a_pos;
attribute vec3 a_normal;
uniform mat4 u_mvp;
uniform mat4 u_model;
uniform mat3 u_normal_mat;
varying vec3 v_world;
varying vec3 v_normal;

void main() {
    vec4 world = u_model * vec4(a_pos, 1.0);
    v_world = world.xyz;
    v_normal = u_normal_mat * a_normal;
    gl_Position = u_mvp * vec4(a_pos, 1.0);
}
"#;

const TORUS_FS: &str = r#"
precision mediump float;
varying vec3 v_world;
varying vec3 v_normal;
uniform vec3 u_base;
uniform float u_ambient;
uniform vec3 u_eye;
uniform float u_specular;
uniform float u_shininess;
uniform vec3 u_light0_pos;
uniform vec3 u_light0_color;
uniform vec3 u_light1_pos;
uniform vec3 u_light1_color;
uniform vec3 u_light2_pos;
uniform vec3 u_light2_color;

vec3 blinn_phong(vec3 n, vec3 view_dir, vec3 light_pos, vec3 light_color) {
    vec3 l = normalize(light_pos - v_world);
    float diffuse = max(dot(n, l), 0.0);
    vec3 half_vec = normalize(l + view_dir);
    float spec = pow(max(dot(n, half_vec), 0.0), u_shininess);
    return light_color * (u_base * diffuse + vec3(spec * u_specular));
}

void main() {
    vec3 n = normalize(v_normal);
    vec3 view_dir = normalize(u_eye - v_world);
    vec3 color = u_base * u_ambient;
    color += blinn_phong(n, view_dir, u_light0_pos, u_light0_color);
    color += blinn_phong(n, view_dir, u_light1_pos, u_light1_color);
    color += blinn_phong(n, view_dir, u_light2_pos, u_light2_color);
    gl_FragColor = vec4(color, 1.0);
}
"#;

const TORUS_BACKGROUND: [f32; 4] = [0.04, 0.05, 0.08, 1.0];

/// Interleaved `vec3 pos + vec3 normal` torus with wrapping indices, outward (CCW) winding.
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

fn render_torus(ctx: &mut GlContext, program: u32, index_count: i32, specular: f32) -> Frame {
    ctx.use_program(program);
    let location = uniform(ctx, program, "u_specular");
    ctx.uniform1f(location, specular);
    ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
    ctx.draw_elements(gl::TRIANGLES, index_count, gl::UNSIGNED_SHORT, 0);
    Frame::from_default(ctx)
}

#[test]
fn scene_blinn_phong_lit_torus_3d() {
    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 192;
    let mut ctx = context(WIDTH, HEIGHT, GlApi::WebGl1, true, false);
    let (vertices, indices) = torus_mesh(32, 16, 1.0, 0.45);
    assert_eq!(indices.len(), 32 * 16 * 6, "1024 triangles");

    let program = link(&mut ctx, TORUS_VS, TORUS_FS);
    ctx.use_program(program);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = upload_array_buffer(&mut ctx, &vertices);
    let position = attrib(&ctx, program, "a_pos");
    let normal = attrib(&ctx, program, "a_normal");
    ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
    ctx.vertex_attrib_pointer(position, 3, gl::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(position);
    ctx.vertex_attrib_pointer(normal, 3, gl::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(normal);

    let ebo = ctx.create_buffer();
    ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(gl::ELEMENT_ARRAY_BUFFER, &u16_bytes(&indices));

    // Torus lies in XY with its hole facing the camera; the z squash makes u_normal_mat
    // differ from u_model's rotation.
    let model = mat4_mul(&rotation_z(25f32.to_radians()), &scale(1.0, 1.0, 0.9));
    let view = translation(0.0, 0.0, -4.5);
    let projection = perspective(45f32.to_radians(), WIDTH as f32 / HEIGHT as f32, 0.5, 20.0);
    let mvp = mat4_mul(&projection, &mat4_mul(&view, &model));
    let normal_mat = mat3_inverse_transpose(&mat3_of(&model));

    ctx.uniform_matrix4fv(uniform(&ctx, program, "u_mvp"), false, &mvp);
    ctx.uniform_matrix4fv(uniform(&ctx, program, "u_model"), false, &model);
    ctx.uniform_matrix3fv(uniform(&ctx, program, "u_normal_mat"), false, &normal_mat);
    ctx.uniform3f(uniform(&ctx, program, "u_base"), 0.35, 0.45, 0.85);
    ctx.uniform1f(uniform(&ctx, program, "u_ambient"), 0.12);
    ctx.uniform3f(uniform(&ctx, program, "u_eye"), 0.0, 0.0, 4.5);
    ctx.uniform1f(uniform(&ctx, program, "u_shininess"), 32.0);
    ctx.uniform3f(uniform(&ctx, program, "u_light0_pos"), 2.5, 2.0, 3.0);
    ctx.uniform3f(uniform(&ctx, program, "u_light0_color"), 1.0, 0.95, 0.9);
    ctx.uniform3f(uniform(&ctx, program, "u_light1_pos"), -3.0, 1.0, 2.0);
    ctx.uniform3f(uniform(&ctx, program, "u_light1_color"), 0.3, 0.6, 1.0);
    ctx.uniform3f(uniform(&ctx, program, "u_light2_pos"), 0.0, -3.0, 1.5);
    ctx.uniform3f(uniform(&ctx, program, "u_light2_color"), 1.0, 0.4, 0.2);

    ctx.enable(gl::DEPTH_TEST);
    ctx.depth_func(gl::LESS);
    ctx.enable(gl::CULL_FACE);
    ctx.cull_face(gl::BACK);
    ctx.front_face(gl::CCW);
    ctx.clear_color(
        TORUS_BACKGROUND[0],
        TORUS_BACKGROUND[1],
        TORUS_BACKGROUND[2],
        TORUS_BACKGROUND[3],
    );
    ctx.clear_depth(1.0);

    let lit = render_torus(&mut ctx, program, indices.len() as i32, 0.8);
    let background = rgba8(TORUS_BACKGROUND);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "torus render reported a GL error"
    );

    // Lit pixels cover the tube; the hole in the middle stays at the clear color.
    let center = (WIDTH as usize / 2, HEIGHT as usize / 2);
    let lit_pixels = lit.count_differing(background, 12);
    assert!(lit_pixels > 8000, "only {lit_pixels} lit pixels");
    for step in 0..8 {
        let angle = step as f32 * std::f32::consts::TAU / 8.0;
        let x = center.0 as f32 + 50.0 * angle.cos();
        let y = center.1 as f32 + 50.0 * angle.sin();
        let pixel = lit.get(x as usize, y as usize);
        assert!(
            differs(pixel, background, 12),
            "ring pixel at angle {step} is background"
        );
    }
    for y in center.1 - 6..center.1 + 6 {
        for x in center.0 - 6..center.0 + 6 {
            assert!(
                close(lit.get(x, y), background, 2),
                "hole pixel ({x},{y}) is covered"
            );
        }
    }

    // The specular term must lift the peak well above the same scene's diffuse flank.
    let diffuse = render_torus(&mut ctx, program, indices.len() as i32, 0.0);
    let (_, _, diffuse_peak) = diffuse.brightest();
    let (peak_x, peak_y, peak) = lit.brightest();
    assert!(
        peak > diffuse_peak + 0.15,
        "specular peak {peak} is not above diffuse peak {diffuse_peak}"
    );
    assert_eq!(
        diffuse.count_above(0.9),
        0,
        "diffuse-only render already saturates"
    );
    assert!(lit.count_above(0.9) > 40, "specular highlight is too small");
    let dx = peak_x as f32 - center.0 as f32;
    let dy = peak_y as f32 - center.1 as f32;
    let radius = dx.hypot(dy);
    assert!(
        (25.0..90.0).contains(&radius),
        "peak at radius {radius} is off the torus ring"
    );
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "specular pass reported a GL error"
    );
}

// ---------------------------------------------------------------------------------------------
// Scene 2: MapLibre-style stencil clip, trivial fill and blended sprite (WebGL 1)
// ---------------------------------------------------------------------------------------------

const STENCIL_VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

const STENCIL_FS: &str = r#"
precision mediump float;
void main() { gl_FragColor = vec4(0.0, 0.0, 0.0, 0.0); }
"#;

const FILL_FS: &str = r#"
precision mediump float;
uniform vec4 u_color;
void main() { gl_FragColor = u_color; }
"#;

const SPRITE_VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const SPRITE_FS: &str = r#"
precision mediump float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;

#[test]
fn scene_maplibre_stencil_and_trivial_fill() {
    const SIZE: u32 = 256;
    let mut ctx = context(SIZE, SIZE, GlApi::WebGl1, false, true);
    let background = [0.0, 0.0, 0.0, 1.0];
    ctx.clear_color(background[0], background[1], background[2], background[3]);

    // One VAO shared by the tile mask, the fill and the sprite.
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let tile = upload_array_buffer(&mut ctx, &TILE_QUAD);
    let positions = upload_array_buffer(&mut ctx, &FULLSCREEN_QUAD);
    let uvs = upload_array_buffer(&mut ctx, &FULLSCREEN_UV);

    let mask_program = link(&mut ctx, STENCIL_VS, STENCIL_FS);
    let fill_program = link(&mut ctx, STENCIL_VS, FILL_FS);
    let sprite_program = link(&mut ctx, SPRITE_VS, SPRITE_FS);

    // The fill shader is the recognized uniform-color fast path.
    let reflected = compile_and_link(STENCIL_VS, FILL_FS, GlApi::WebGl1, &[])
        .expect("compile_and_link the fill shader");
    assert!(
        matches!(
            reflected.fs.reflection.trivial,
            Some(TrivialFragment::UniformColor { .. })
        ),
        "fill shader was not classified as a uniform-color trivial fragment: {:?}",
        reflected.fs.reflection.trivial
    );

    let position = attrib(&ctx, fill_program, "a_pos");
    let sprite_position = attrib(&ctx, sprite_program, "a_pos");
    let sprite_uv = attrib(&ctx, sprite_program, "a_uv");
    ctx.bind_buffer(gl::ARRAY_BUFFER, positions);
    ctx.vertex_attrib_pointer(sprite_position, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(sprite_position);
    ctx.bind_buffer(gl::ARRAY_BUFFER, uvs);
    ctx.vertex_attrib_pointer(sprite_uv, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(sprite_uv);

    // Pass 1: write stencil 1 over a centered tile mask with color writes disabled.
    ctx.color_mask(true, true, true, true);
    ctx.stencil_mask(0xFF);
    ctx.clear(gl::COLOR_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
    ctx.use_program(mask_program);
    ctx.enable(gl::STENCIL_TEST);
    ctx.stencil_func(gl::ALWAYS, 1, 0xFF);
    ctx.stencil_op(gl::KEEP, gl::KEEP, gl::REPLACE);
    ctx.color_mask(false, false, false, false);
    ctx.bind_buffer(gl::ARRAY_BUFFER, tile);
    ctx.vertex_attrib_pointer(position, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(position);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);

    // Pass 2: fullscreen red fill, clipped to the stencil tile.
    ctx.color_mask(true, true, true, true);
    ctx.use_program(fill_program);
    ctx.stencil_func(gl::EQUAL, 1, 0xFF);
    ctx.stencil_op(gl::KEEP, gl::KEEP, gl::KEEP);
    ctx.bind_buffer(gl::ARRAY_BUFFER, positions);
    ctx.vertex_attrib_pointer(position, 2, gl::FLOAT, false, 8, 0);
    ctx.uniform4f(uniform(&ctx, fill_program, "u_color"), 1.0, 0.0, 0.0, 1.0);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "stencil fill reported a GL error"
    );

    let filled = Frame::from_default(&ctx);
    let red = [255, 0, 0, 255];
    assert!(
        close(filled.get(128, 128), red, 1),
        "tile center is not filled"
    );
    assert!(
        close(filled.get(70, 128), red, 1),
        "tile interior near the left edge"
    );
    assert!(
        close(filled.get(186, 128), red, 1),
        "tile interior near the right edge"
    );
    assert!(
        close(filled.get(30, 128), rgba8(background), 1),
        "fill leaked left of the tile"
    );
    assert!(
        close(filled.get(226, 128), rgba8(background), 1),
        "fill leaked right of the tile"
    );
    assert!(
        close(filled.get(128, 30), rgba8(background), 1),
        "fill leaked above the tile"
    );

    // Pass 3: alpha-blended 4x4 sprite over the tile, still stencil-clipped.
    let texture = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_2D, texture);
    let sprite: Vec<u8> = (0..4 * 4).flat_map(|_| [0u8, 0, 255, 128]).collect();
    ctx.tex_image_2d(
        gl::TEXTURE_2D,
        0,
        gl::RGBA,
        4,
        4,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        Some(&sprite),
    );
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE as i32);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "sprite texture setup reported a GL error"
    );

    ctx.use_program(sprite_program);
    ctx.uniform1i(uniform(&ctx, sprite_program, "u_tex"), 0);
    ctx.enable(gl::BLEND);
    ctx.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "sprite pass reported a GL error"
    );

    let blended = Frame::from_default(&ctx);
    let expected = [127, 0, 128, 191];
    assert!(
        close(blended.get(128, 128), expected, 2),
        "center sprite blend"
    );
    assert!(
        close(blended.get(100, 160), expected, 2),
        "lower-left sprite blend"
    );
    assert!(
        close(blended.get(30, 128), rgba8(background), 1),
        "sprite leaked outside the tile"
    );
    assert!(
        close(blended.get(128, 226), rgba8(background), 1),
        "sprite leaked below the tile"
    );
    assert!(
        differs(blended.get(128, 128), filled.get(128, 128), 20),
        "sprite did not change the tile"
    );
}

// ---------------------------------------------------------------------------------------------
// Scene 3: WebGL 2 instanced triangles, UBO, derivatives, FBO readback, blit and texture sample
// ---------------------------------------------------------------------------------------------

const INSTANCED_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_offset;
layout(location = 2) in vec3 a_color;
uniform Scene {
    vec2 u_scale;
    vec2 u_bias;
};
flat out vec3 v_color;
out vec3 v_world;

void main() {
    vec2 p = a_pos * u_scale + a_offset + u_bias;
    v_world = vec3(p, p.x * 0.5);
    v_color = a_color;
    gl_Position = vec4(p, 0.0, 1.0);
}
"#;

const INSTANCED_FS: &str = r#"#version 300 es
precision highp float;
flat in vec3 v_color;
in vec3 v_world;
out vec4 fragColor;

void main() {
    vec3 n = normalize(cross(dFdx(v_world), dFdy(v_world)));
    float ndl = abs(dot(n, vec3(0.0, 0.0, 1.0)));
    fragColor = vec4(v_color * (0.25 + 0.75 * ndl), 1.0);
}
"#;

const SAMPLE_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
out vec2 v_uv;

void main() {
    v_uv = a_pos * 0.5 + 0.5;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const SAMPLE_FS: &str = r#"#version 300 es
precision highp float;
uniform sampler2D u_src;
in vec2 v_uv;
out vec4 fragColor;

void main() { fragColor = vec4(texture(u_src, v_uv).rgb * 0.5, 1.0); }
"#;

#[test]
fn scene_webgl2_instanced_ubo_derivatives_fbo_blit() {
    const SIZE: u32 = 128;
    const SIDE: usize = SIZE as usize;
    let mut ctx = context(SIZE, SIZE, GlApi::WebGl2, true, false);

    // Offscreen target: RGBA8 color texture plus a depth renderbuffer.
    let color_texture = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_2D, color_texture);
    ctx.tex_image_2d(
        gl::TEXTURE_2D,
        0,
        gl::RGBA8,
        SIZE as i32,
        SIZE as i32,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        None,
    );
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
    let depth_buffer = ctx.create_renderbuffer();
    ctx.bind_renderbuffer(gl::RENDERBUFFER, depth_buffer);
    ctx.renderbuffer_storage(
        gl::RENDERBUFFER,
        gl::DEPTH_COMPONENT16,
        SIZE as i32,
        SIZE as i32,
    );
    let framebuffer = ctx.create_framebuffer();
    ctx.bind_framebuffer(gl::FRAMEBUFFER, framebuffer);
    ctx.framebuffer_texture_2d(
        gl::FRAMEBUFFER,
        gl::COLOR_ATTACHMENT0,
        gl::TEXTURE_2D,
        color_texture,
        0,
    );
    ctx.framebuffer_renderbuffer(
        gl::FRAMEBUFFER,
        gl::DEPTH_ATTACHMENT,
        gl::RENDERBUFFER,
        depth_buffer,
    );
    assert_eq!(
        ctx.check_framebuffer_status(gl::FRAMEBUFFER),
        gl::FRAMEBUFFER_COMPLETE,
        "offscreen framebuffer is incomplete"
    );

    let program = link(&mut ctx, INSTANCED_VS, INSTANCED_FS);
    ctx.use_program(program);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    upload_array_buffer(&mut ctx, &[-0.5, -0.5, 0.5, -0.5, 0.0, 0.5]);
    ctx.vertex_attrib_pointer(0, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    upload_array_buffer(&mut ctx, &[-0.5, 0.5, 0.5, 0.5, -0.5, -0.5, 0.5, -0.5]);
    ctx.vertex_attrib_pointer(1, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    upload_array_buffer(
        &mut ctx,
        &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0],
    );
    ctx.vertex_attrib_pointer(2, 3, gl::FLOAT, false, 12, 0);
    ctx.enable_vertex_attrib_array(2);
    ctx.vertex_attrib_divisor(2, 1);

    // Scene block: 4 x f32, so scale then bias, as the flattened block expects.
    let ubo = ctx.create_buffer();
    ctx.bind_buffer(gl::UNIFORM_BUFFER, ubo);
    ctx.buffer_data(gl::UNIFORM_BUFFER, &f32_bytes(&[0.6, 0.6, 0.0, 0.0]));
    let block = ctx.get_uniform_block_index(program, "Scene");
    assert_ne!(block, gl::INVALID_INDEX, "missing Scene uniform block");
    ctx.bind_buffer_base(gl::UNIFORM_BUFFER, 2, ubo);
    ctx.uniform_block_binding(program, block, 2);

    ctx.viewport(0, 0, SIZE as i32, SIZE as i32);
    ctx.enable(gl::DEPTH_TEST);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
    ctx.draw_arrays_instanced(gl::TRIANGLES, 0, 3, 4);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "instanced draw reported a GL error"
    );

    // Faceted normal from cross(dFdx, dFdy) of a plane z = x/2: n.z = 1/sqrt(1.25).
    let shade = 0.25 + 0.75 * (1.0 / 1.25f32.sqrt());
    let expect = |channel: f32| (channel * shade * 255.0 + 0.5) as u8;
    let quadrants = [
        ((32, 38), [expect(1.0), expect(0.0), expect(0.0), 255]),
        ((96, 38), [expect(0.0), expect(1.0), expect(0.0), 255]),
        ((32, 102), [expect(0.0), expect(0.0), expect(1.0), 255]),
        ((96, 102), [expect(1.0), expect(1.0), expect(0.0), 255]),
    ];

    let offscreen = Frame::read(&mut ctx, SIDE, SIDE);
    for ((x, y), expected) in quadrants {
        let pixel = offscreen.get(x, y);
        assert!(
            close(pixel, expected, 6),
            "quadrant ({x},{y}) = {pixel:?}, want {expected:?}"
        );
    }
    // Outside the instanced triangles the target keeps its clear color.
    assert!(
        close(offscreen.get(2, 2), [0, 0, 0, 255], 1),
        "offscreen clear color"
    );

    // Blit the FBO into the default framebuffer and require an exact copy.
    ctx.bind_framebuffer(gl::READ_FRAMEBUFFER, framebuffer);
    ctx.bind_framebuffer(gl::DRAW_FRAMEBUFFER, 0);
    ctx.blit_framebuffer(
        0,
        0,
        SIZE as i32,
        SIZE as i32,
        0,
        0,
        SIZE as i32,
        SIZE as i32,
        gl::COLOR_BUFFER_BIT,
        gl::LINEAR,
    );
    ctx.bind_framebuffer(gl::FRAMEBUFFER, 0);
    let blitted = Frame::from_default(&ctx);
    for y in 0..SIDE {
        for x in 0..SIDE {
            assert!(
                close(blitted.get(x, y), offscreen.get(x, y), 1),
                "blit mismatch at ({x},{y}): {:?} vs {:?}",
                blitted.get(x, y),
                offscreen.get(x, y)
            );
        }
    }

    // Second pass: sample the FBO color texture and tint it, proving the attachment round-trips.
    let sample_program = link(&mut ctx, SAMPLE_VS, SAMPLE_FS);
    ctx.use_program(sample_program);
    let quad = ctx.create_vertex_array();
    ctx.bind_vertex_array(quad);
    upload_array_buffer(&mut ctx, &FULLSCREEN_QUAD);
    let quad_position = attrib(&ctx, sample_program, "a_pos");
    ctx.vertex_attrib_pointer(quad_position, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(quad_position);
    ctx.bind_texture(gl::TEXTURE_2D, color_texture);
    ctx.uniform1i(uniform(&ctx, sample_program, "u_src"), 0);
    ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "texture sample pass reported a GL error"
    );

    let sampled = Frame::from_default(&ctx);
    for ((x, y), _) in quadrants {
        let source = offscreen.get(x, y);
        let expected = [source[0] / 2, source[1] / 2, source[2] / 2, 255];
        assert!(
            close(sampled.get(x, y), expected, 3),
            "sampled texel at ({x},{y}) = {:?}, want {expected:?}",
            sampled.get(x, y)
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Scene 4: cube-map sky and mipmapped checkerboard floor (WebGL 1)
// ---------------------------------------------------------------------------------------------

const SKY_VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
uniform float u_dir_z;
varying vec3 v_dir;
void main() {
    v_dir = vec3(a_pos.x * 2.0, a_pos.y * 2.0, u_dir_z);
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const SKY_FS: &str = r#"
precision mediump float;
uniform samplerCube u_sky;
varying vec3 v_dir;
void main() { gl_FragColor = textureCube(u_sky, v_dir); }
"#;

const FLOOR_VS: &str = r#"
precision highp float;
attribute vec3 a_pos;
uniform mat4 u_view_proj;
varying vec2 v_uv;
void main() {
    v_uv = a_pos.xz * 0.5;
    gl_Position = u_view_proj * vec4(a_pos, 1.0);
}
"#;

const FLOOR_FS: &str = r#"
precision mediump float;
uniform sampler2D u_floor;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_floor, v_uv); }
"#;

/// Six solid faces: +X red, -X cyan, +Y green, -Y magenta, +Z blue, -Z yellow.
fn cube_face_colors() -> [[u8; 4]; 6] {
    [
        [255, 0, 0, 255],
        [0, 255, 255, 255],
        [0, 255, 0, 255],
        [255, 0, 255, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ]
}

fn checkerboard(size: u32, light: u8, dark: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let value = if (x + y) % 2 == 0 { light } else { dark };
            data.extend_from_slice(&[value, value, value, 255]);
        }
    }
    data
}

#[test]
fn scene_cubemap_and_mipmapped_floor() {
    const SIZE: u32 = 256;
    let mut ctx = context(SIZE, SIZE, GlApi::WebGl1, false, false);
    let background = [0.0, 0.0, 0.0, 1.0];
    ctx.clear_color(background[0], background[1], background[2], background[3]);
    ctx.clear(gl::COLOR_BUFFER_BIT);

    let sky = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_CUBE_MAP, sky);
    for (face, color) in cube_face_colors().iter().enumerate() {
        let texels: Vec<u8> = (0..8 * 8).flat_map(|_| *color).collect();
        ctx.tex_image_2d(
            gl::TEXTURE_CUBE_MAP_POSITIVE_X + face as u32,
            0,
            gl::RGBA,
            8,
            8,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            Some(&texels),
        );
    }
    ctx.tex_parameteri(
        gl::TEXTURE_CUBE_MAP,
        gl::TEXTURE_MIN_FILTER,
        gl::LINEAR as i32,
    );
    ctx.tex_parameteri(
        gl::TEXTURE_CUBE_MAP,
        gl::TEXTURE_MAG_FILTER,
        gl::LINEAR as i32,
    );

    let sky_program = link(&mut ctx, SKY_VS, SKY_FS);
    ctx.use_program(sky_program);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    upload_array_buffer(&mut ctx, &FULLSCREEN_QUAD);
    let sky_position = attrib(&ctx, sky_program, "a_pos");
    ctx.vertex_attrib_pointer(sky_position, 2, gl::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(sky_position);
    ctx.uniform1i(uniform(&ctx, sky_program, "u_sky"), 0);

    // Looking down +Z: the center is +Z (blue), the sides are +-X, up/down are +-Y.
    let dir_z = uniform(&ctx, sky_program, "u_dir_z");
    ctx.uniform1f(dir_z, 1.0);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "cube-map pass reported a GL error"
    );
    let front = Frame::from_default(&ctx);
    let faces = cube_face_colors();
    assert!(
        close(front.get(128, 128), faces[4], 1),
        "center should sample +Z blue"
    );
    assert!(
        close(front.get(230, 128), faces[0], 1),
        "right should sample +X red"
    );
    assert!(
        close(front.get(26, 128), faces[1], 1),
        "left should sample -X cyan"
    );
    assert!(
        close(front.get(128, 20), faces[2], 1),
        "top should sample +Y green"
    );
    assert!(
        close(front.get(128, 236), faces[3], 1),
        "bottom should sample -Y magenta"
    );

    // Flip the view direction to reach the -Z face, which is otherwise behind the camera.
    ctx.clear(gl::COLOR_BUFFER_BIT);
    ctx.uniform1f(dir_z, -1.0);
    ctx.draw_arrays(gl::TRIANGLES, 0, 6);
    let back = Frame::from_default(&ctx);
    assert!(
        close(back.get(128, 128), faces[5], 1),
        "center should sample -Z yellow"
    );
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "back-facing cube pass reported a GL error"
    );

    // Mipmapped checkerboard floor: sharp near the viewer, averaged far away.
    let floor = ctx.create_texture();
    ctx.bind_texture(gl::TEXTURE_2D, floor);
    ctx.tex_image_2d(
        gl::TEXTURE_2D,
        0,
        gl::RGBA,
        16,
        16,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        Some(&checkerboard(16, 255, 0)),
    );
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_S, gl::REPEAT as i32);
    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_T, gl::REPEAT as i32);
    ctx.generate_mipmap(gl::TEXTURE_2D);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "mipmap generation reported a GL error"
    );

    let floor_program = link(&mut ctx, FLOOR_VS, FLOOR_FS);
    ctx.use_program(floor_program);
    let floor_vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(floor_vao);
    upload_array_buffer(
        &mut ctx,
        &[
            -8.0, 0.0, -1.2, 8.0, 0.0, -1.2, -8.0, 0.0, -40.0, -8.0, 0.0, -40.0, 8.0, 0.0, -1.2,
            8.0, 0.0, -40.0,
        ],
    );
    let floor_position = attrib(&ctx, floor_program, "a_pos");
    ctx.vertex_attrib_pointer(floor_position, 3, gl::FLOAT, false, 12, 0);
    ctx.enable_vertex_attrib_array(floor_position);

    // Camera 1.2 above the floor looking down -Z; the floor fills the lower half.
    let view = translation(0.0, -1.2, 0.0);
    let projection = perspective(60f32.to_radians(), 1.0, 0.5, 200.0);
    let view_proj = mat4_mul(&projection, &view);
    ctx.uniform_matrix4fv(
        uniform(&ctx, floor_program, "u_view_proj"),
        false,
        &view_proj,
    );
    ctx.uniform1i(uniform(&ctx, floor_program, "u_floor"), 0);

    let draw_floor = |ctx: &mut GlContext| -> Frame {
        ctx.clear(gl::COLOR_BUFFER_BIT);
        ctx.draw_arrays(gl::TRIANGLES, 0, 6);
        Frame::from_default(ctx)
    };

    ctx.tex_parameteri(
        gl::TEXTURE_2D,
        gl::TEXTURE_MIN_FILTER,
        gl::LINEAR_MIPMAP_LINEAR as i32,
    );
    let mipmapped = draw_floor(&mut ctx);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "mipmapped floor reported a GL error"
    );

    ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
    let aliased = draw_floor(&mut ctx);
    assert_eq!(
        ctx.get_error(),
        gl::NO_ERROR,
        "unmipmapped floor reported a GL error"
    );

    // Rows just below the far edge are minified into mip 1+, so they average to mid grey.
    let (far_min, far_max) = mipmapped.band(100, 156, 136, 150);
    let (alias_min, alias_max) = aliased.band(100, 156, 136, 150);
    assert!(
        far_max - far_min < 0.2,
        "distant mipmapped rows still alias: {far_min}..{far_max}"
    );
    assert!(
        (far_min - 0.5).abs() < 0.12,
        "distant rows are not mid grey: {far_min}..{far_max}"
    );
    assert!(
        alias_max - alias_min > 0.5,
        "unmipmapped distant rows should alias, got {alias_min}..{alias_max}"
    );

    // Rows near the bottom magnify the texture, so the checkerboard stays sharp.
    let (near_min, near_max) = mipmapped.band(100, 156, 200, 250);
    assert!(
        near_max - near_min > 0.5,
        "near rows lost the checkerboard: {near_min}..{near_max}"
    );
    assert!(
        near_min < 0.2,
        "near rows are missing the dark checks: {near_min}..{near_max}"
    );
    assert!(
        near_max > 0.8,
        "near rows are missing the light checks: {near_min}..{near_max}"
    );
}
