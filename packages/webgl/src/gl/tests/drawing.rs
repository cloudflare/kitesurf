// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertex kernels, float fetch paths, framebuffers, and budget checks.

use super::*;

/// 24-vertex, 36-index unit box: four corners per face so every face keeps its normal.
pub(super) fn box_geometry() -> (Vec<f32>, Vec<u16>) {
    const CORNERS: [[f32; 3]; 8] = [
        [-1.0, -1.0, -1.0],
        [1.0, -1.0, -1.0],
        [1.0, 1.0, -1.0],
        [-1.0, 1.0, -1.0],
        [-1.0, -1.0, 1.0],
        [1.0, -1.0, 1.0],
        [1.0, 1.0, 1.0],
        [-1.0, 1.0, 1.0],
    ];
    // Per face: its four corner indices in counter-clockwise order, and its normal.
    const FACES: [([usize; 4], [f32; 3]); 6] = [
        ([4, 5, 6, 7], [0.0, 0.0, 1.0]),
        ([1, 0, 3, 2], [0.0, 0.0, -1.0]),
        ([5, 1, 2, 6], [1.0, 0.0, 0.0]),
        ([0, 4, 7, 3], [-1.0, 0.0, 0.0]),
        ([7, 6, 2, 3], [0.0, 1.0, 0.0]),
        ([0, 1, 5, 4], [0.0, -1.0, 0.0]),
    ];
    let mut vertices = Vec::with_capacity(24 * 6);
    let mut indices = Vec::with_capacity(36);
    for (face, (corners, normal)) in FACES.iter().enumerate() {
        let base = (face * 4) as u16;
        for corner in corners {
            vertices.extend_from_slice(&CORNERS[*corner]);
            vertices.extend_from_slice(normal);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (vertices, indices)
}

/// Packs `f32` values as little-endian bytes for `bufferData`.
pub(super) fn as_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

pub(super) const INSTANCED_BOX_VS: &str = r#"precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_proj;
        varying vec3 v_normal;
        void main() {
            gl_Position = u_proj * a_instance * vec4(a_pos, 1.0);
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
        }"#;

pub(super) const INSTANCED_BOX_FS: &str = r#"precision mediump float;
        varying vec3 v_normal;
        void main() { gl_FragColor = vec4(normalize(v_normal) * 0.5 + 0.5, 1.0); }"#;

/// Binds the box, its indices and `instances`' matrices at `divisor`, and returns the program.
pub(super) fn instanced_box_program(
    ctx: &mut GlContext,
    instances: &[[f32; 16]],
    divisor: u32,
) -> u32 {
    let prog = link(ctx, INSTANCED_BOX_VS, INSTANCED_BOX_FS);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let (vertices, indices) = box_geometry();
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    let ibo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
    let mut index_bytes = Vec::new();
    for index in &indices {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
    let flat: Vec<f32> = instances
        .iter()
        .flat_map(|matrix| matrix.iter().copied())
        .collect();
    let instance_vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, instance_vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&flat));
    for column in 0..4u32 {
        let loc = 2 + column;
        ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, 64, column as usize * 16);
        ctx.enable_vertex_attrib_array(loc);
        ctx.vertex_attrib_divisor(loc, divisor);
    }
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_proj"),
        false,
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    prog
}

/// A `scale`-sized box translated to `(x, y)`, in column-major order.
pub(super) fn box_instance(x: f32, y: f32, scale: f32) -> [f32; 16] {
    [
        scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, x, y, 0.0, 1.0,
    ]
}

/// Renders `instances` boxes from `base_instance` and returns the pixels, with the vertex
/// kernel enabled or disabled. The caller asserts which arm actually ran.
pub(super) fn render_instanced_boxes(
    ctx: &mut GlContext,
    prog: u32,
    base_instance: u32,
    instances: u32,
    kernel: bool,
) -> Vec<u8> {
    let saved = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
    if kernel {
        ctx.programs.get_mut(&prog).expect("program").vs_fast = saved.clone();
    }
    ctx.vs_plan = None;
    let (_, indices) = box_geometry();
    let indices: Vec<u32> = indices.iter().map(|&index| u32::from(index)).collect();
    ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
    ctx.draw_indices(
        PrimitiveMode::Triangles,
        &indices,
        base_instance,
        instances,
        false,
        None,
    );
    // Put the kernel back so the next arm starts from the same program.
    ctx.programs.get_mut(&prog).expect("program").vs_fast = saved;
    let (width, height) = ctx.dimensions();
    ctx.read_pixels(0, 0, width as i32, height as i32)
}

/// The instanced kernel rasterizes exactly the pixels the `ShaderVm` produces.
#[test]
fn instanced_kernel_matches_the_vm_pixels() {
    let mut ctx = context(GlApi::WebGl1);
    let instances = [
        box_instance(-0.55, -0.55, 0.5),
        box_instance(0.55, -0.55, 0.45),
        box_instance(-0.55, 0.55, 0.4),
        box_instance(0.55, 0.55, 0.6),
    ];
    let prog = instanced_box_program(&mut ctx, &instances, 1);
    let want = render_instanced_boxes(&mut ctx, prog, 0, instances.len() as u32, false);
    assert!(ctx.vs_plan.is_none(), "the VM arm must not build a plan");
    let got = render_instanced_boxes(&mut ctx, prog, 0, instances.len() as u32, true);
    assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
    let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
    assert!(
        lit > 20,
        "the draw covered {lit} pixels, err {}",
        ctx.get_error()
    );
    assert_eq!(got, want, "the instanced kernel changed a pixel");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn instanced_chunked_draw_binds_each_instance() {
    // Negative control: a draw that starts at `base_instance = 2` must bind instance 2,
    // not instance 0, so chunking an instanced draw across groups keeps its matrices.
    let mut ctx = context(GlApi::WebGl1);
    let instances = [
        box_instance(-0.7, 0.0, 0.2),
        box_instance(-0.2, 0.0, 0.3),
        box_instance(0.3, 0.0, 0.45),
        box_instance(0.7, 0.0, 0.25),
    ];
    let prog = instanced_box_program(&mut ctx, &instances, 1);
    let want = render_instanced_boxes(&mut ctx, prog, 2, 2, false);
    let got = render_instanced_boxes(&mut ctx, prog, 2, 2, true);
    assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
    let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
    assert!(
        lit > 8,
        "the draw covered {lit} pixels, err {}",
        ctx.get_error()
    );
    assert_eq!(got, want, "a chunked instanced draw changed a pixel");
    // Instances 0 and 1 sit at different places, so ignoring the base instance shows up.
    let all = render_instanced_boxes(&mut ctx, prog, 0, 4, true);
    assert_ne!(all, got, "the base instance was ignored");
}

#[test]
fn shared_instance_matrix_at_divisor_two_matches_the_vm() {
    // Negative control: `divisor = 2` gives two instances the same matrix, so both halves
    // must read element `instance / 2` exactly as the VM does.
    let mut ctx = context(GlApi::WebGl1);
    let instances = [
        box_instance(-0.45, 0.0, 0.45),
        box_instance(0.45, 0.0, 0.45),
    ];
    let prog = instanced_box_program(&mut ctx, &instances, 2);
    let want = render_instanced_boxes(&mut ctx, prog, 0, 4, false);
    let got = render_instanced_boxes(&mut ctx, prog, 0, 4, true);
    assert!(ctx.vs_plan.is_some(), "the kernel arm must build a plan");
    let lit = want.chunks_exact(4).filter(|pixel| pixel[0] != 0).count();
    assert!(
        lit > 20,
        "the draw covered {lit} pixels, err {}",
        ctx.get_error()
    );
    assert_eq!(got, want, "a shared instance matrix changed a pixel");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn per_vertex_instance_matrix_stays_on_the_vm() {
    // Negative control: with `divisor = 0` the matrix differs per vertex, so the stage
    // expands past the plan's term cap and the draw stays on the VM.
    let mut ctx = context(GlApi::WebGl1);
    let instances = [box_instance(-0.5, 0.0, 0.3), box_instance(0.5, 0.0, 0.3)];
    let prog = instanced_box_program(&mut ctx, &instances, 0);
    assert!(
        ctx.programs.get(&prog).expect("program").vs_fast.is_some(),
        "no kernel"
    );
    render_instanced_boxes(&mut ctx, prog, 0, 2, true);
    assert!(
        ctx.vs_plan.is_none(),
        "a per-vertex matrix must not bind per instance"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// ABBA throughput of the vertex kernel on `three_inst`: 10,000 instanced boxes.
#[test]
#[ignore = "timing harness: run with --release --ignored --nocapture"]
fn instanced_cubes_vertex_throughput() {
    use std::time::Instant;

    const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            attribute mat4 a_instance;
            uniform mat4 u_proj;
            uniform mat4 u_view;
            varying vec3 v_normal;
            void main() {
                gl_Position = u_proj * u_view * a_instance * vec4(a_pos, 1.0);
                v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
            }"#;
    const FS: &str = r#"precision mediump float;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                vec3 n = normalize(v_normal);
                float d = max(dot(n, normalize(vec3(0.3, 0.55, 1.0))), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + 0.88 * d), 1.0);
            }"#;
    const INSTANCES: u32 = 10_000;
    const GRID: u32 = 100;

    let mut ctx = GlContext::new(ContextConfig {
        width: 48,
        height: 48,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(&mut ctx, VS, FS);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let (vertices, indices) = box_geometry();
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    let ibo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
    let mut index_bytes = Vec::new();
    for index in &indices {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
    // One small cube per grid cell, so the frame keeps every instance on screen.
    let mut matrices = Vec::with_capacity(INSTANCES as usize * 16);
    for index in 0..INSTANCES {
        let (cell_x, cell_y) = ((index % GRID) as f32, (index / GRID) as f32);
        let scale = 0.6 / GRID as f32;
        let (tx, ty) = (
            cell_x / GRID as f32 * 2.0 - 1.0,
            cell_y / GRID as f32 * 2.0 - 1.0,
        );
        matrices.extend_from_slice(&[
            scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, 0.0, 0.0, 0.0, scale, 0.0, tx, ty, 0.0, 1.0,
        ]);
    }
    let instance_vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, instance_vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&matrices));
    for column in 0..4u32 {
        let loc = 2 + column;
        ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, 64, column as usize * 16);
        ctx.enable_vertex_attrib_array(loc);
        ctx.vertex_attrib_divisor(loc, 1);
    }
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_proj"),
        false,
        &[
            1.6, 0.0, 0.0, 0.0, 0.0, 1.6, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_view"),
        false,
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    let base = ctx.get_uniform_location(prog, "u_base");
    ctx.uniform3f(base, 0.35, 0.45, 0.85);
    ctx.enable(constants::DEPTH_TEST);
    ctx.clear_color(0.04, 0.05, 0.08, 1.0);
    // A per-frame uniform write invalidates the folded plan, as an animated scene does.
    let frame = move |ctx: &mut GlContext, tint: f32| {
        ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.draw_elements_instanced(
            constants::TRIANGLES,
            indices.len() as i32,
            constants::UNSIGNED_SHORT,
            0,
            INSTANCES as i32,
        );
    };
    // The fastest frame, so a busy host does not report its own contention as a result.
    let time = |ctx: &mut GlContext| {
        for index in 0..3 {
            frame(ctx, 1.0 + index as f32 * 0.01);
        }
        let mut best = f64::INFINITY;
        for index in 0..16 {
            let start = Instant::now();
            frame(ctx, 1.0 + index as f32 * 0.01);
            best = best.min(start.elapsed().as_secs_f64() * 1e3);
        }
        best
    };
    let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
    assert!(
        kernel.is_some(),
        "the instanced box stage must match the kernel"
    );
    let mut on = Vec::new();
    let mut off = Vec::new();
    for round in 0..2 {
        // A B B A: the outer rounds cancel any drift between the two arms.
        let arms = if round == 0 {
            [true, false, false, true]
        } else {
            [false, true, true, false]
        };
        for arm in arms {
            if let Some(program) = ctx.programs.get_mut(&prog) {
                program.vs_fast = if arm { kernel.clone() } else { None };
            }
            ctx.vs_plan = None;
            let ms = time(&mut ctx);
            assert_eq!(
                ctx.vs_plan.is_some(),
                arm,
                "the plan was not the arm under test"
            );
            if arm {
                on.push(ms)
            } else {
                off.push(ms)
            };
        }
    }
    let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
    let (on, off) = (best(&on), best(&off));
    let (width, height) = ctx.dimensions();
    let covered = ctx
        .read_pixels(0, 0, width as i32, height as i32)
        .chunks_exact(4)
        .filter(|pixel| pixel[0] != 10 || pixel[1] != 12)
        .count();
    assert!(
        covered > 100,
        "the timed draw covered {covered} pixels, err {}",
        ctx.get_error()
    );
    assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
    println!(
        "three_inst {INSTANCES} boxes x {} verts, {width}x{height}, {covered} covered, \
             {} batches: kernel {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
        vertices.len() / 6,
        ctx.last_vertex_batches,
        off / on
    );
}

/// ABBA throughput of the vertex kernel on `lit_sphere_3d`: a 2,304-triangle lit mesh.
#[test]
#[ignore = "timing harness: run with --release --ignored --nocapture"]
fn lit_mesh_vertex_throughput() {
    use std::time::Instant;

    const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            uniform mat4 u_mvp;
            uniform mat3 u_model;
            varying vec3 v_normal;
            void main() {
                gl_Position = u_mvp * vec4(a_pos, 1.0);
                v_normal = normalize(u_model * a_normal);
            }"#;
    const FS: &str = r#"precision mediump float;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                float d = max(dot(normalize(v_normal), normalize(vec3(0.3, 0.55, 1.0))), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + 0.88 * d), 1.0);
            }"#;
    const SEGMENTS: u32 = 24;
    const RINGS: u32 = 48;

    let mut ctx = GlContext::new(ContextConfig {
        width: 96,
        height: 96,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(&mut ctx, VS, FS);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    // A UV sphere: (SEGMENTS + 1) x (RINGS + 1) vertices and SEGMENTS x RINGS x 2 tris.
    let mut vertices = Vec::new();
    let mut indices: Vec<u16> = Vec::new();
    for ring in 0..=RINGS {
        let v = ring as f32 / RINGS as f32 * core::f32::consts::PI;
        let (sin_v, cos_v) = v.sin_cos();
        for segment in 0..=SEGMENTS {
            let u = segment as f32 / SEGMENTS as f32 * core::f32::consts::TAU;
            let (sin_u, cos_u) = u.sin_cos();
            vertices.extend_from_slice(&[sin_v * cos_u, cos_v, sin_v * sin_u]);
            vertices.extend_from_slice(&[sin_v * cos_u, cos_v, sin_v * sin_u]);
        }
    }
    for ring in 0..RINGS {
        for segment in 0..SEGMENTS {
            let at = (ring * (SEGMENTS + 1) + segment) as u16;
            let next = at + (SEGMENTS + 1) as u16;
            indices.extend_from_slice(&[at, next, at + 1, at + 1, next, next + 1]);
        }
    }
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &as_bytes(&vertices));
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    let ibo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
    let mut index_bytes = Vec::new();
    for index in &indices {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_mvp"),
        false,
        &[
            0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.uniform_matrix3fv(
        ctx.get_uniform_location(prog, "u_model"),
        false,
        &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
    );
    let base = ctx.get_uniform_location(prog, "u_base");
    ctx.uniform3f(base, 0.35, 0.45, 0.85);
    ctx.enable(constants::DEPTH_TEST);
    ctx.clear_color(0.04, 0.05, 0.08, 1.0);
    let count = indices.len() as i32;
    let frame = move |ctx: &mut GlContext, tint: f32| {
        ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, count, constants::UNSIGNED_SHORT, 0);
    };
    // The fastest frame, so a busy host does not report its own contention as a result.
    let time = |ctx: &mut GlContext| {
        for index in 0..3 {
            frame(ctx, 1.0 + index as f32 * 0.01);
        }
        let mut best = f64::INFINITY;
        for index in 0..16 {
            let start = Instant::now();
            frame(ctx, 1.0 + index as f32 * 0.01);
            best = best.min(start.elapsed().as_secs_f64() * 1e3);
        }
        best
    };
    let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
    assert!(
        kernel.is_some(),
        "the lit sphere stage must match the kernel"
    );
    let op_count = kernel.as_ref().map_or(0, VsFastKernel::op_count);
    let mut on = Vec::new();
    let mut off = Vec::new();
    for round in 0..2 {
        let arms = if round == 0 {
            [true, false, false, true]
        } else {
            [false, true, true, false]
        };
        for arm in arms {
            if let Some(program) = ctx.programs.get_mut(&prog) {
                program.vs_fast = if arm { kernel.clone() } else { None };
            }
            ctx.vs_plan = None;
            let ms = time(&mut ctx);
            assert_eq!(
                ctx.vs_plan.is_some(),
                arm,
                "the plan was not the arm under test"
            );
            if arm {
                on.push(ms)
            } else {
                off.push(ms)
            };
        }
    }
    let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
    let (on, off) = (best(&on), best(&off));
    let (width, height) = ctx.dimensions();
    let covered = ctx
        .read_pixels(0, 0, width as i32, height as i32)
        .chunks_exact(4)
        .filter(|pixel| pixel[0] != 10 || pixel[1] != 12)
        .count();
    assert!(
        covered > 100,
        "the timed draw covered {covered} pixels, err {}",
        ctx.get_error()
    );
    assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
    println!(
        "lit_sphere_3d {SEGMENTS}x{RINGS}, {} tris, {width}x{height}, {covered} covered, \
             {} batches ({} ops): kernel {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
        indices.len() / 3,
        ctx.last_vertex_batches,
        op_count,
        off / on
    );
}

/// The folded plan rasterizes exactly the pixels the `ShaderVm` produces.
#[test]
fn vertex_kernel_matches_the_vm_pixels() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec3 a_pos;\nattribute vec3 a_normal;\n\
             uniform mat4 u_proj;\nuniform mat4 u_model;\nuniform mat3 u_normal_mat;\n\
             varying vec3 v_normal;\n\
             void main(){v_normal=normalize(u_normal_mat*a_normal);\
             gl_Position=u_proj*(u_model*vec4(a_pos,1.0));}",
        "precision mediump float;\nvarying vec3 v_normal;\n\
             void main(){gl_FragColor=vec4(normalize(v_normal)*0.5+0.5,1.0);}",
    );
    assert!(
        ctx.programs.get(&prog).expect("program").vs_fast.is_some(),
        "no vertex kernel"
    );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut vertices = Vec::new();
    for value in [
        -0.9f32, -0.9, 0.0, 0.0, 0.0, 1.0, 0.9, -0.9, 0.0, 0.0, 1.0, 0.0, 0.0, 0.9, 0.0, 1.0, 0.0,
        0.0,
    ] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_proj"),
        false,
        &[
            1.2, 0.0, 0.0, 0.0, 0.0, 1.2, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.1, -0.2, 0.0, 1.0,
        ],
    );
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_model"),
        false,
        &[
            0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.05, 0.1, 0.0, 1.0,
        ],
    );
    ctx.uniform_matrix3fv(
        ctx.get_uniform_location(prog, "u_normal_mat"),
        false,
        &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
    );
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let kernel = ctx.read_pixels(0, 0, 8, 8);
    // Drop the kernel and re-draw: the VM must produce the identical frame.
    if let Some(program) = ctx.programs.get_mut(&prog) {
        program.vs_fast = None;
    }
    ctx.vs_plan = None;
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let vm = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(kernel, vm, "the folded plan and the VM disagree");
    assert!(kernel
        .chunks_exact(4)
        .any(|pixel| pixel[0] != 0 || pixel[1] != 0));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn repeated_draws_reuse_vertex_setup_until_a_uniform_changes() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let color = ctx.get_uniform_location(prog, "u_color");
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
    assert!(ctx.programs.get(&prog).expect("program").vs_setup_stable);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    let gen = uniform_gen(&ctx, prog);
    assert_eq!(ctx.last_vs_draw, (prog, gen));

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    assert_eq!(
        ctx.last_vs_draw,
        (prog, gen),
        "an unchanged program re-ran init_draw"
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 255, 0, 255],
        "uniform change reused stale setup"
    );
    assert_ne!(uniform_gen(&ctx, prog), gen);
    assert_eq!(ctx.last_vs_draw, (prog, uniform_gen(&ctx, prog)));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn relinking_the_same_program_invalidates_the_draw_cache() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    let gen = uniform_gen(&ctx, prog);
    assert!(ctx.programs.get(&prog).expect("program").vs_setup_stable);

    // Re-linking the same id with a shifted triangle must not keep the old setup regs.
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(
        vs,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos+vec2(10.0),0.0,1.0);}",
    );
    assert!(ctx.compile_shader(vs));
    ctx.attach_shader(prog, vs);
    assert!(ctx.link_program(prog));
    assert_ne!(
        uniform_gen(&ctx, prog),
        gen,
        "relink must invalidate the cached setup"
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 0, 0, 255],
        "stale setup from the previous link"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn contiguous_float_fetch_handles_aligned_layouts_and_short_buffers() {
    let floats: Vec<f32> = (0..12).map(|i| i as f32 + 0.5).collect();
    let data: Vec<u8> = floats
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let attrib = ResolvedAttrib {
        slot: 0,
        enabled: true,
        generic: [0.0; 4],
        data_index: 0,
        size: 3,
        comp_size: 4,
        stride: 12,
        offset: 0,
        ty: constants::FLOAT,
        normalized: false,
        divisor: 0,
        is_float: true,
        integer_input: false,
    };
    let mut bases = [0usize; 16];
    for (lane, base) in bases.iter_mut().enumerate().take(4) {
        *base = lane * 12;
    }
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    assert!(write_float_lanes_contiguous(
        &attrib,
        &data,
        &bases,
        &mut inputs
    ));
    for lane in 0..4 {
        let base = lane as f32 * 3.0;
        assert_lane(&inputs, 0, lane, [base + 0.5, base + 1.5, base + 2.5, 1.0]);
    }

    // An unaligned offset must fall back to the byte-wise reader.
    let unaligned = ResolvedAttrib {
        offset: 2,
        ..attrib
    };
    assert!(!write_float_lanes_contiguous(
        &unaligned,
        &data,
        &bases,
        &mut inputs
    ));

    // A lane past the buffer end falls back, and the slow path still zero-fills it.
    let short = 1.0f32.to_le_bytes();
    let short_attrib = ResolvedAttrib {
        size: 2,
        stride: 0,
        ..attrib
    };
    let mut short_inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    assert!(!write_float_lanes_contiguous(
        &short_attrib,
        &short,
        &[0; 16],
        &mut short_inputs
    ));
    write_float_lanes(&short_attrib, &short, &[0; 16], &mut short_inputs);
    assert_lane(&short_inputs, 0, 0, [1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn contiguous_float_fast_paths_match_slow_bit_for_bit() {
    let floats: Vec<f32> = (0..256).map(|i| i as f32 * 0.5 - 3.0).collect();
    let data: Vec<u8> = floats
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let stride = 32usize;
    let offset = 4usize;
    let mut sequential = [0usize; 16];
    for (lane, base) in sequential.iter_mut().enumerate() {
        *base = offset + lane * stride;
    }
    let uniform = [offset + 3 * stride; 16];
    let mut shuffled = [0usize; 16];
    for (lane, base) in shuffled.iter_mut().enumerate() {
        *base = offset + ((lane * 7) % 16) * stride;
    }
    let mut unaligned = sequential;
    unaligned[3] = offset + 2;
    let mut out_of_bounds = sequential;
    out_of_bounds[5] = 4096;

    for size in 1..=4usize {
        let attrib = ResolvedAttrib {
            slot: 1,
            enabled: true,
            generic: [0.0; 4],
            data_index: 0,
            size,
            comp_size: 4,
            stride,
            offset,
            ty: constants::FLOAT,
            normalized: false,
            divisor: 0,
            is_float: true,
            integer_input: false,
        };
        for (bases, expected_fast) in [
            (&uniform, true),
            (&sequential, true),
            (&shuffled, true),
            (&unaligned, false),
            (&out_of_bounds, false),
        ] {
            let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
            let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
            let fast_ok = write_float_lanes_contiguous(&attrib, &data, bases, &mut fast);
            assert_eq!(fast_ok, expected_fast, "size={size} bases={bases:?}");
            if fast_ok {
                write_float_lanes_slow(&attrib, &data, bases, &mut slow);
                for lane in 0..16 {
                    let fast_lane = fast[1].to_array()[lane];
                    let slow_lane = slow[1].to_array()[lane];
                    assert_eq!(
                        fast_lane.to_bits(),
                        slow_lane.to_bits(),
                        "size={size} lane={lane} bases={bases:?}"
                    );
                    for component in 1..4usize {
                        let fast_lane = fast[1 + component].to_array()[lane];
                        let slow_lane = slow[1 + component].to_array()[lane];
                        assert_eq!(
                            fast_lane.to_bits(),
                            slow_lane.to_bits(),
                            "size={size} component={component} lane={lane} bases={bases:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn sequential_float_fetch_matches_slow_bit_for_bit() {
    let floats: Vec<f32> = (0..512).map(|i| i as f32 * 0.25 - 2.0).collect();
    let data: Vec<u8> = floats
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    for size in 1..=4usize {
        for stride in [8usize, 12, 24, 28, 32, 36] {
            let offset = 4usize;
            let attrib = ResolvedAttrib {
                slot: 2,
                enabled: true,
                generic: [0.0; 4],
                data_index: 0,
                size,
                comp_size: 4,
                stride,
                offset,
                ty: constants::FLOAT,
                normalized: false,
                divisor: 0,
                is_float: true,
                integer_input: false,
            };
            for first_index in [0u32, 3] {
                let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let mut bases = [0usize; 16];
                for (lane, base) in bases.iter_mut().enumerate() {
                    *base = (first_index as usize + lane)
                        .saturating_mul(stride)
                        .saturating_add(offset);
                }
                write_float_lanes_slow(&attrib, &data, &bases, &mut slow);
                let ok = write_float_lanes_sequential(&attrib, &data, first_index, &mut fast);
                let in_range =
                    (first_index as usize + 15) * stride + offset + size * 4 <= data.len();
                let expected_ok = in_range && stride / 4 >= size;
                assert_eq!(
                    ok, expected_ok,
                    "size={size} stride={stride} first={first_index}"
                );
                if ok {
                    for lane in 0..16 {
                        for comp in 0..4usize {
                            assert_eq!(
                                fast[2 + comp].to_array()[lane].to_bits(),
                                slow[2 + comp].to_array()[lane].to_bits(),
                                "size={size} stride={stride} first={first_index} \
                                     lane={lane} comp={comp}"
                            );
                        }
                    }
                }
            }
        }
    }
    let attrib = ResolvedAttrib {
        slot: 0,
        enabled: true,
        generic: [0.0; 4],
        data_index: 0,
        size: 3,
        comp_size: 4,
        stride: 12,
        offset: 0,
        ty: constants::FLOAT,
        normalized: false,
        divisor: 0,
        is_float: true,
        integer_input: false,
    };
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    assert!(!write_float_lanes_sequential(
        &attrib,
        &data,
        u32::MAX,
        &mut inputs
    ));
    let unaligned = ResolvedAttrib {
        offset: 2,
        ..attrib
    };
    assert!(!write_float_lanes_sequential(
        &unaligned,
        &data,
        0,
        &mut inputs
    ));
}

#[test]
fn lane_pattern_caches_only_full_periodic_batches() {
    // 24 vertices over 10 instances packs into full 16-lane batches that repeat every 3.
    assert_eq!(LanePattern::new(24, 10).period, 3);
    // 36 over 4 instances is 144 lanes, so the pattern repeats every 9 batches.
    assert_eq!(LanePattern::new(36, 4).period, 9);
    // 10 over 10 instances leaves a padded tail batch, so nothing may be cached.
    assert_eq!(LanePattern::new(10, 10).period, 0);
    assert_eq!(LanePattern::new(0, 5).period, 0);
    // A period past the cache bound falls back to classifying every batch.
    assert_eq!(LanePattern::new(17 * 16, 1).period, 0);
}

#[test]
fn lane_pattern_matches_per_batch_classification() {
    for (len, group) in [
        (24usize, 10u32),
        (36, 7),
        (10, 10),
        (16, 3),
        (48, 2),
        (5, 5),
        (37, 4),
    ] {
        let vertices: Vec<u32> = (0..len as u32).collect();
        let mut pattern = LanePattern::new(vertices.len(), group);
        let mut lane_indices = [0u32; 16];
        let mut filled = 0usize;
        let mut batch = 0usize;
        for _ in 0..group {
            let mut offset = 0;
            while offset < vertices.len() {
                let take = (16 - filled).min(vertices.len() - offset);
                lane_indices[filled..filled + take]
                    .copy_from_slice(&vertices[offset..offset + take]);
                filled += take;
                offset += take;
                if filled == 16 {
                    let cached = pattern.classify(&lane_indices);
                    let direct = LaneRuns::classify(&lane_indices);
                    assert_eq!(
                        (cached.sequential, cached.halves),
                        (direct.sequential, direct.halves),
                        "len={len} group={group} batch={batch}"
                    );
                    batch += 1;
                    filled = 0;
                }
            }
        }
    }
}

#[test]
fn halves_float_fetch_matches_slow_bit_for_bit() {
    let floats: Vec<f32> = (0..512).map(|i| i as f32 * 0.25 - 2.0).collect();
    let data: Vec<u8> = floats
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    for size in 1..=4usize {
        for stride in [4usize, 8, 12, 16, 20, 24, 28, 32, 36] {
            let offset = 4usize;
            let attrib = ResolvedAttrib {
                slot: 2,
                enabled: true,
                generic: [0.0; 4],
                data_index: 0,
                size,
                comp_size: 4,
                stride,
                offset,
                ty: constants::FLOAT,
                normalized: false,
                divisor: 0,
                is_float: true,
                integer_input: false,
            };
            for (first, second) in [(0u32, 8u32), (3, 0), (1, 2)] {
                let mut fast = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let mut slow = [Lane16::zero(); MAX_ATTRIB_SLOTS];
                let mut bases = [0usize; 16];
                for lane in 0..8 {
                    bases[lane] = (first as usize + lane)
                        .saturating_mul(stride)
                        .saturating_add(offset);
                    bases[8 + lane] = (second as usize + lane)
                        .saturating_mul(stride)
                        .saturating_add(offset);
                }
                write_float_lanes_slow(&attrib, &data, &bases, &mut slow);
                let ok = write_float_lanes_halves(&attrib, &data, first, second, &mut fast);
                let in_range = (first as usize + 7)
                    .saturating_mul(stride)
                    .saturating_add(offset)
                    .saturating_add(size * 4)
                    <= data.len()
                    && (second as usize + 7)
                        .saturating_mul(stride)
                        .saturating_add(offset)
                        .saturating_add(size * 4)
                        <= data.len();
                let step = stride / 4;
                let supported = matches!(
                    (step, size),
                    (1, 1)
                        | (2, 2)
                        | (3, 3)
                        | (4, 4)
                        | (6, 3)
                        | (7, 3)
                        | (8, 3)
                        | (8, 2)
                        | (7, 1)
                        | (3, 2)
                        | (4, 3)
                        | (5, 3)
                );
                let expected_ok = in_range && step >= size && supported;
                assert_eq!(
                    ok, expected_ok,
                    "size={size} stride={stride} first={first} second={second}"
                );
                if ok {
                    for lane in 0..16 {
                        for comp in 0..4usize {
                            assert_eq!(
                                fast[2 + comp].to_array()[lane].to_bits(),
                                slow[2 + comp].to_array()[lane].to_bits(),
                                "size={size} stride={stride} first={first} second={second} \
                                     lane={lane} comp={comp}"
                            );
                        }
                    }
                }
            }
        }
    }
    let attrib = ResolvedAttrib {
        slot: 0,
        enabled: true,
        generic: [0.0; 4],
        data_index: 0,
        size: 3,
        comp_size: 4,
        stride: 12,
        offset: 0,
        ty: constants::FLOAT,
        normalized: false,
        divisor: 0,
        is_float: true,
        integer_input: false,
    };
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    assert!(!write_float_lanes_halves(
        &attrib,
        &data,
        u32::MAX,
        0,
        &mut inputs
    ));
    let unaligned = ResolvedAttrib {
        offset: 2,
        ..attrib
    };
    assert!(!write_float_lanes_halves(
        &unaligned,
        &data,
        0,
        1,
        &mut inputs
    ));
}

#[test]
fn append_clip_vertices_outcodes_match_clip_outcode() {
    let values = [
        0.0f32,
        -1.0,
        1.0,
        2.0,
        -2.0,
        1e-6,
        -1e-6,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        0.5,
        -0.5,
        3.0,
        -3.0,
        1e30,
    ];
    let mut outputs = vec![Lane16::zero(); CLIP_HEADER_FLOATS];
    outputs[0] = Lane16::from_array(values);
    outputs[1] = Lane16::from_array(core::array::from_fn(|i| values[15 - i]));
    outputs[2] = Lane16::from_array(core::array::from_fn(|i| values[(i * 3) % 16]));
    outputs[3] = Lane16::from_array(core::array::from_fn(|i| values[(i * 5) % 16]));
    for batch_len in [1usize, 5, 16] {
        let mut out = ClipVerts::new();
        out.begin(0);
        let mut codes = [0xAAu8; 16];
        append_clip_vertices(
            &outputs,
            batch_len,
            0,
            &mut out,
            Some(&mut codes[..batch_len]),
        );
        for (lane, &code) in codes.iter().enumerate().take(batch_len) {
            let at = lane * out.stride();
            assert_eq!(
                code,
                clip_outcode_at(out.flat(), at),
                "lane={lane} batch_len={batch_len}"
            );
        }
        assert!(
            codes[batch_len..].iter().all(|&byte| byte == 0xAA),
            "wrote past batch_len={batch_len}"
        );
    }
}

#[test]
fn fetches_float_attributes_with_unaligned_stride() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let mut data = vec![0xEEu8; 2];
    for vertex in 0..4u32 {
        data.extend_from_slice(&(vertex as f32 + 0.5).to_le_bytes());
        data.extend_from_slice(&(vertex as f32 * 2.0 + 0.25).to_le_bytes());
        data.extend_from_slice(&[0xAA, 0xBB]);
    }
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &data);
    // `vertexAttribPointer` rejects unaligned pointers, so seed the fetch layout directly.
    {
        let attrib = &mut ctx.vaos.get_mut(&vao).expect("vao").attribs[0];
        attrib.enabled = true;
        attrib.size = 2;
        attrib.ty = constants::FLOAT;
        attrib.normalized = false;
        attrib.stride = 10;
        attrib.offset = 2;
        attrib.buffer = buffer;
    }

    let indices = [0u32, 1, 2, 3, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let inputs = fetch_attribs(&ctx, vao, &[0], &indices, &[0u32; 16]);
    for lane in 0..4 {
        let vertex = lane as f32;
        assert_lane(
            &inputs,
            0,
            lane,
            [vertex + 0.5, vertex * 2.0 + 0.25, 0.0, 1.0],
        );
    }
    assert_lane(&inputs, 0, 4, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn sub_image_updates_in_place_and_survives_rejection() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    let base: Vec<u8> = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        2,
        2,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        Some(&base),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let sub = [200u8, 201, 202, 203];
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        1,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &sub,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let read = move |ctx: &GlContext| {
        ctx.textures
            .get(&texture)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("texture readback")
            .2
    };
    let pixels = read(&ctx);
    assert_eq!(&pixels[0..4], &base[0..4]);
    assert_eq!(&pixels[4..8], &sub);

    // An origin outside the level fails before the first write, so the texel survives.
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        2,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &sub,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(&read(&ctx)[4..8], &sub);
}

pub(super) fn depth_texture(ctx: &mut GlContext) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::DEPTH_COMPONENT16,
        8,
        8,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_SHORT,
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

#[test]
fn depth_texture_round_trips_rendered_depth_and_samples_in_second_pass() {
    let mut ctx = context(GlApi::WebGl2);
    let depth = depth_texture(&mut ctx);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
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

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    ctx.clear_depth(1.0);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    // Negative control: before the draw the attached texture holds the clear value.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    let mut depth_pixels = vec![0.0f32; 8 * 8];
    assert!(ctx
        .textures
        .get(&depth)
        .expect("depth texture")
        .copy_level_depth_f32(0, 0, &mut depth_pixels));
    assert!(depth_pixels.iter().all(|depth| *depth == 1.0));

    // Rendering writes 0.5 to every covered pixel, proving the plane is flushed.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    depth_pixels.fill(0.0);
    assert!(ctx
        .textures
        .get(&depth)
        .expect("depth texture")
        .copy_level_depth_f32(0, 0, &mut depth_pixels));
    let center = 4 * 8 + 4;
    assert!(
        (depth_pixels[center] - 0.5).abs() < 1e-3,
        "center depth {}",
        depth_pixels[center]
    );

    // Second pass samples the depth texture and writes depth into color.
    let sample = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_depth;\n\
             void main(){gl_FragColor=vec4(texture2D(u_depth,v_uv).r);}",
    );
    ctx.use_program(sample);
    let location = ctx.get_uniform_location(sample, "u_depth");
    ctx.active_texture(constants::TEXTURE0);
    ctx.bind_texture(constants::TEXTURE_2D, depth);
    ctx.uniform1i(location, 0);
    ctx.disable(constants::DEPTH_TEST);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let pixel = center_pixel(&mut ctx);
    assert!(
        (i32::from(pixel[0]) - 128).abs() <= 2,
        "sampled depth {}",
        pixel[0]
    );
}

fn sampled_depth_pixel(api: GlApi, internal: u32, ty: u32) -> [u8; 4] {
    let mut ctx = context(api);
    if api == GlApi::WebGl1 {
        ctx.enable_extension("WEBGL_depth_texture");
    }
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        internal,
        1,
        1,
        constants::DEPTH_COMPONENT,
        ty,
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
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    ctx.clear_depth(0.25);
    ctx.clear(constants::DEPTH_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v_uv;\n\
             void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_depth;\n\
             void main(){gl_FragColor=vec4(texture2D(u_depth,v_uv));}",
    );
    ctx.use_program(prog);
    let location = ctx.get_uniform_location(prog, "u_depth");
    ctx.active_texture(constants::TEXTURE0);
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.uniform1i(location, 0);
    ctx.disable(constants::DEPTH_TEST);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    center_pixel(&mut ctx)
}

/// WebGL 2 samples depth textures as `(D, 0, 0, 1)`; WebGL 1 samples `(D, D, D, 1)`.
#[test]
fn webgl2_depth_texture_samples_red_only_and_webgl1_repeats_depth() {
    let webgl2 = sampled_depth_pixel(
        GlApi::WebGl2,
        constants::DEPTH_COMPONENT16,
        constants::UNSIGNED_SHORT,
    );
    assert!((i32::from(webgl2[0]) - 64).abs() <= 2, "webgl2 {webgl2:?}");
    assert_eq!(webgl2[1], 0, "webgl2 {webgl2:?}");
    assert_eq!(webgl2[2], 0, "webgl2 {webgl2:?}");
    assert_eq!(webgl2[3], 255, "webgl2 {webgl2:?}");

    let webgl1 = sampled_depth_pixel(
        GlApi::WebGl1,
        constants::DEPTH_COMPONENT,
        constants::UNSIGNED_INT,
    );
    assert!((i32::from(webgl1[0]) - 64).abs() <= 2, "webgl1 {webgl1:?}");
    assert!((i32::from(webgl1[1]) - 64).abs() <= 2, "webgl1 {webgl1:?}");
    assert!((i32::from(webgl1[2]) - 64).abs() <= 2, "webgl1 {webgl1:?}");
    assert_eq!(webgl1[3], 255, "webgl1 {webgl1:?}");
}

#[test]
fn float_framebuffer_preserves_hdr_values_above_one() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_color_buffer_float");
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA32F,
        8,
        8,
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
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear_color(2.0, 1.5, 0.5, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let mut floats = vec![0.0f32; 8 * 8 * 4];
    assert!(ctx
        .textures
        .get(&texture)
        .expect("float texture")
        .copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(&floats[0..4], &[2.0, 1.5, 0.5, 1.0]);

    // The 8-bit read path still clamps, proving the plane stayed float.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(ctx.read_pixels(4, 4, 1, 1), vec![255, 255, 128, 255]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn rgba16f_storage_charges_eight_bytes_per_texel() {
    let mut ctx = context(GlApi::WebGl2);
    let baseline = ctx.memory_used_bytes();
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let before_upload = ctx.memory_used_bytes();
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, constants::RGBA16F, 2048, 1024);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(texture.level_bytes(0, 0), 16 * 1024 * 1024);
    assert_eq!(texture.byte_size(), 16 * 1024 * 1024);
    assert_eq!(ctx.memory_used_bytes() - before_upload, 16 * 1024 * 1024);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    ctx.delete_texture(tex);
    assert_eq!(ctx.memory_used_bytes(), baseline);
}

#[test]
fn rgba16f_uploads_subimages_mipmaps_and_samples() {
    use crate::math::Lane4;
    use crate::texture::f16_to_f32;

    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    let bits = [0x3c00u16, 0x0000, 0x3800, 0x4000];
    let bytes: Vec<u8> = bits.iter().flat_map(|b| b.to_le_bytes()).collect();
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        1,
        1,
        constants::RGBA,
        constants::HALF_FLOAT,
        Some(&bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(texture.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert_eq!(texture.level_bytes(0, 0), 8);
    let mut floats = [0.0f32; 4];
    assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(floats, [1.0, 0.0, 0.5, 2.0]);

    let tex2 = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex2);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        1,
        1,
        constants::RGBA,
        constants::FLOAT,
        Some(&rgba_bytes([0.5, -2.0, 0.0, 1.5])),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex2).expect("texture");
    assert_eq!(texture.level_bytes(0, 0), 8);
    let mut floats = [0.0f32; 4];
    assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(floats, [0.5, -2.0, 0.0, 1.5]);

    let sub_bits = [0x4000u16, 0xc000, 0x0001, 0x3c00];
    let sub: Vec<u8> = sub_bits.iter().flat_map(|b| b.to_le_bytes()).collect();
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::HALF_FLOAT,
        &sub,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&tex2).expect("texture");
    assert_eq!(texture.level_bytes(0, 0), 8);
    let mut floats = [0.0f32; 4];
    assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(floats, [2.0, -2.0, f16_to_f32(0x0001), 1.0]);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    let mip_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, mip_tex);
    let mut bytes = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let red = match (x % 2, y % 2) {
                (0, 0) => 0.0,
                (1, 0) => 1.0,
                (0, 1) => 2.0,
                _ => 4.0,
            };
            for c in [red, 0.0, 0.0, 1.0] {
                let half = crate::texture::f32_to_f16(c);
                bytes.extend_from_slice(&half.to_le_bytes());
            }
        }
    }
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        4,
        4,
        constants::RGBA,
        constants::HALF_FLOAT,
        Some(&bytes),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.enable_extension("EXT_color_buffer_float");
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let texture = ctx.textures.get(&mip_tex).expect("texture");
    assert_eq!(texture.mip_count(), 3);
    assert_eq!(texture.level_bytes(0, 0), 16 * 8);
    assert_eq!(texture.level_bytes(0, 1), 4 * 8);
    assert_eq!(texture.level_bytes(0, 2), 8);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    let state = SamplerState {
        min_filter: FilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let sample = texture.sample_2d(&state, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
    assert_eq!(sample[0].to_f32s()[0], 1.75);
    assert_eq!(sample[3].to_f32s()[0], 1.0);
    let fetch = texture.texel_fetch_2d(Lane4::splat_f32(1.0), Lane4::splat_f32(0.0), Lane4::zero());
    assert_eq!(fetch[0].to_f32s()[0], 1.0);
    assert_eq!(fetch[3].to_f32s()[0], 1.0);
}

#[test]
fn rgba16f_fbo_round_trip_evicts_to_half_storage_and_resamples() {
    use crate::math::Lane4;

    let mut ctx = context(GlApi::WebGl2);
    ctx.enable_extension("EXT_color_buffer_half_float");
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA16F,
        2,
        2,
        constants::RGBA,
        constants::HALF_FLOAT,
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
    let prog = solid_program(&mut ctx, 1.25, 0.5, -0.75, 1.0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 2, 2);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    // Unbinding leaves the Rgba32F plane pending until a sync or sample uploads it.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    let texture = ctx.textures.get(&tex).expect("texture");
    assert_eq!(texture.level_format(0, 0), Some(TexFormat::Rgba16F));
    assert_eq!(texture.level_bytes(0, 0), 2 * 2 * 8);
    let mut floats = vec![0.0f32; 16];
    assert!(texture.copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(&floats[0..4], &[1.25, 0.5, -0.75, 1.0]);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    ctx.evict_inactive_fbo_targets(None);
    assert!(ctx.framebuffers.get(&fbo).expect("fbo").target_evicted);
    assert_eq!(
        ctx.framebuffers.get(&fbo).expect("fbo").target.byte_size(),
        0
    );
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let bytes = ctx.read_pixels_typed(0, 0, 1, 1, constants::RGBA, constants::FLOAT);
    let got: [f32; 4] =
        core::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()));
    assert_eq!(got, [1.25, 0.5, -0.75, 1.0]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    assert_eq!(
        ctx.textures.get(&tex).expect("texture").level_bytes(0, 0),
        32
    );

    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    let texture = ctx.textures.get(&tex).expect("texture");
    let state = SamplerState {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let sample = texture.sample_2d(&state, Lane4::splat_f32(0.5), Lane4::splat_f32(0.5));
    assert_eq!(sample[0].to_f32s()[0], 1.25);
    assert_eq!(sample[1].to_f32s()[0], 0.5);
    assert_eq!(sample[2].to_f32s()[0], -0.75);
    assert_eq!(sample[3].to_f32s()[0], 1.0);
}

#[test]
fn mrt_writes_and_reads_both_attachments_independently() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("OES_texture_float");
    ctx.enable_extension("WEBGL_draw_buffers");
    let color0 = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, color0);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let color1 = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, color1);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        8,
        8,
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
        color0,
        0,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT1,
        constants::TEXTURE_2D,
        color1,
        0,
    );
    ctx.draw_buffers(&[constants::COLOR_ATTACHMENT0, constants::COLOR_ATTACHMENT1]);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\nvoid main(){\n\
             gl_FragData[0]=vec4(1.0,0.0,0.0,1.0);\n\
             gl_FragData[1]=vec4(0.0,1.0,0.5,1.0);\n}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let center = (4 * 8 + 4) * 4;
    let (_, _, bytes) = ctx
        .textures
        .get(&color0)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("color0 readback");
    assert_eq!(&bytes[center..center + 4], &[255, 0, 0, 255]);
    let mut floats = vec![0.0f32; 8 * 8 * 4];
    assert!(ctx
        .textures
        .get(&color1)
        .expect("color1")
        .copy_level_rgba32f(0, 0, &mut floats));
    assert_eq!(&floats[center..center + 4], &[0.0, 1.0, 0.5, 1.0]);
}

#[test]
fn gl_frag_color_broadcasts_to_active_draw_buffers() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.enable_extension("WEBGL_draw_buffers");
    let mut textures = Vec::new();
    for _ in 0..2 {
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        textures.push(texture);
    }
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    for (index, texture) in textures.iter().enumerate() {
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
    let vs = "precision highp float;\nattribute vec2 a_pos;\n\
         void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let broadcast_fs = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\n\
         void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";
    let prog = link(&mut ctx, vs, broadcast_fs);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    let center = (4 * 8 + 4) * 4;
    for texture in &textures {
        let mut bytes = vec![0u8; 8 * 8 * 4];
        assert!(ctx
            .textures
            .get(texture)
            .expect("attachment texture")
            .copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(
            &bytes[center..center + 4],
            &[255, 0, 0, 255],
            "gl_FragColor broadcasts to every active draw buffer"
        );
    }

    // An early return still broadcasts the value written before it.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let returning_fs = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\n\
         uniform float u_zero;\n\
         void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);\
         if(u_zero<1.0){return;}\
         gl_FragColor=vec4(0.0,0.0,1.0,1.0);}";
    let returning = link(&mut ctx, vs, returning_fs);
    ctx.use_program(returning);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    for texture in &textures {
        let mut bytes = vec![0u8; 8 * 8 * 4];
        assert!(ctx
            .textures
            .get(texture)
            .expect("attachment texture")
            .copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(&bytes[center..center + 4], &[255, 0, 0, 255]);
    }

    // Negative control: without the shader directive, gl_FragColor does not broadcast
    // and a draw with a missing fragment output reports INVALID_OPERATION.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    let plain_fs = "precision mediump float;\n\
         void main(){gl_FragColor=vec4(0.0,0.0,1.0,1.0);}";
    let plain = link(&mut ctx, vs, plain_fs);
    ctx.use_program(plain);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);
    for texture in &textures {
        let mut bytes = vec![0u8; 8 * 8 * 4];
        assert!(ctx
            .textures
            .get(texture)
            .expect("attachment texture")
            .copy_level_rgba8(0, 0, &mut bytes));
        assert_eq!(&bytes[center..center + 4], &[0, 0, 0, 255]);
    }
}

/// The default framebuffer advertises one color buffer, so extra MRT outputs are dropped
/// there and only the bound FBO's `drawBuffers` mapping decides where a plane lands.
#[test]
fn maplibre_redeclaration_and_mrt_outputs_draw_through_gl() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){gl_Position=vec4(a_pos,0.0,1.0);}
"#;
    let maplibre_fs = r#"#version 300 es
precision highp float;
out vec4 fragColor;
out highp vec4 fragColor;
void main(){fragColor=vec4(1.0,0.0,0.0,1.0);}
"#;
    let prog = link(&mut ctx, vs, maplibre_fs);
    let outputs = ctx
        .programs
        .get(&prog)
        .and_then(|program| program.compiled.as_ref())
        .expect("compiled")
        .fs
        .reflection
        .color_output_count;
    assert_eq!(outputs, 1);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

    let mrt_fs = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 c0;
layout(location = 1) out vec4 c1;
layout(location = 2) out vec4 c2;
layout(location = 3) out vec4 c3;
void main(){
  c0=vec4(1.0,0.0,0.0,1.0);
  c1=vec4(0.0,1.0,0.0,1.0);
  c2=vec4(0.0,0.0,1.0,1.0);
  c3=vec4(0.5,0.5,0.5,1.0);
}
"#;
    let mrt = link(&mut ctx, vs, mrt_fs);
    let outputs = ctx
        .programs
        .get(&mrt)
        .and_then(|program| program.compiled.as_ref())
        .expect("compiled")
        .fs
        .reflection
        .color_output_count;
    assert_eq!(outputs, 4);
    // The default framebuffer has one color buffer, so the extra planes are dropped.
    ctx.use_program(mrt);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

    let mut textures = Vec::new();
    for _ in 0..4 {
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        textures.push(texture);
    }
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    for (index, texture) in textures.iter().enumerate() {
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0 + index as u32,
            constants::TEXTURE_2D,
            *texture,
            0,
        );
    }
    ctx.draw_buffers(&[
        constants::COLOR_ATTACHMENT0,
        constants::COLOR_ATTACHMENT1,
        constants::COLOR_ATTACHMENT2,
        constants::COLOR_ATTACHMENT3,
    ]);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.sync_framebuffer(fbo);

    let center = (4 * 8 + 4) * 4;
    let want = [
        [255u8, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [128, 128, 128, 255],
    ];
    for (index, texture) in textures.iter().enumerate() {
        let (_, _, bytes) = ctx
            .textures
            .get(texture)
            .and_then(|texture| texture.copy_rgba8(0, 0))
            .expect("color readback");
        assert_eq!(
            &bytes[center..center + 4],
            &want[index],
            "attachment {index}"
        );
    }
}

#[test]
fn incomplete_framebuffer_rejects_draw_clear_and_read() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\n\
             void main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);
    assert!(ctx.read_pixels(0, 0, 1, 1).is_empty());
    assert_eq!(ctx.get_error(), constants::INVALID_FRAMEBUFFER_OPERATION);

    // A 0x0 attachment is incomplete as well.
    let empty = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, empty);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        0,
        0,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        empty,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_ATTACHMENT
    );

    // Negative control: the default framebuffer still draws and clears.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn rejects_invalid_depth_viewport_and_blend_factors() {
    let mut ctx = context(GlApi::WebGl1);
    ctx.depth_range(0.8, 0.2);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.depth_range(0.2, 0.8);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.viewport(0, 0, -1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.viewport(0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.blend_func(constants::ONE, 0x9999);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.blend_func(constants::ONE, constants::SRC_ALPHA_SATURATE);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.blend_func_separate(
        constants::ONE,
        constants::SRC_ALPHA_SATURATE,
        constants::ONE,
        constants::ZERO,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.blend_func_separate(
        constants::ONE,
        constants::ZERO,
        constants::ONE,
        constants::SRC_ALPHA_SATURATE,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    // `SRC_ALPHA_SATURATE` stays a valid source factor.
    ctx.blend_func(constants::SRC_ALPHA_SATURATE, constants::ZERO);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn budget_rejects_oversized_uploads_and_resize_without_mutating() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        depth: true,
        max_memory_bytes: 2048,
        ..ContextConfig::default()
    })
    .expect("context");
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    // 16x16 is the largest side this budget advertises, so the refusal is the memory cap.
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        16,
        16,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.textures.get(&texture).expect("texture").byte_size(), 0);

    // Negative control: an upload inside the budget still succeeds.
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.textures.get(&texture).expect("texture").byte_size(),
        8 * 8 * 4
    );

    assert!(ctx.resize(64, 64).is_err());
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.dimensions(), (8, 8));
}

pub(super) fn make_context(
    width: u32,
    height: u32,
    api: GlApi,
    depth: bool,
    alpha: bool,
    budget: usize,
) -> GlContext {
    GlContext::new(ContextConfig {
        width,
        height,
        api,
        depth,
        stencil: false,
        alpha,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: budget,
    })
    .expect("context")
}

pub(super) fn fs_offset_of(ctx: &GlContext, prog: u32, name: &str) -> usize {
    ctx.programs
        .get(&prog)
        .and_then(|program| program.compiled.as_ref())
        .and_then(|compiled| {
            compiled
                .uniforms
                .iter()
                .find(|uniform| uniform.name == name)
        })
        .and_then(|uniform| uniform.fs_offset)
        .expect("fs uniform offset") as usize
}

pub(super) const ES3_VS: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
pub(super) const ES3_VS_UV: &str = "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
        out vec2 v_uv;\nvoid main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}";

#[test]
fn blit_out_of_range_source_rect_is_clipped() {
    let mut ctx = make_context(4, 4, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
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
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::DRAW_FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    // An 8-wide source rect over a 4-wide target used to panic in target.rs.
    ctx.blit_framebuffer(
        0,
        0,
        8,
        4,
        0,
        0,
        4,
        4,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(&ctx.read_pixels(0, 0, 1, 1), &[0, 255, 0, 255]);
}

#[test]
fn blit_extent_overflow_sets_invalid_value() {
    let mut ctx = context(GlApi::WebGl2);
    // `i32::MAX - (-1)` overflows i32; it must be rejected, not wrapped or panicked.
    ctx.blit_framebuffer(
        -1,
        0,
        i32::MAX,
        1,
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
fn blit_huge_rect_does_not_allocate_a_huge_snapshot() {
    let mut ctx = make_context(1, 1, GlApi::WebGl2, false, true, DEFAULT_MAX_MEMORY_BYTES);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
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
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::DRAW_FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    let before = ctx.memory_used_bytes();
    ctx.blit_framebuffer(
        0,
        0,
        4096,
        4096,
        0,
        0,
        4096,
        4096,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.memory_used_bytes(),
        before,
        "snapshot clamps to the 1x1 source"
    );
}

#[test]
fn mat4_vertex_attribute_delivers_all_four_columns() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin mat4 a_m;\nin vec3 a_pos;\n\
             out vec4 v1;\nvoid main(){v1=a_m[1];gl_Position=vec4(a_pos,1.0);}",
        "#version 300 es\nprecision highp float;\nin vec4 v1;\nout vec4 fragColor;\n\
             void main(){fragColor=v1;}",
    );
    let m_loc = ctx.get_attrib_location(prog, "a_m");
    let pos_loc = ctx.get_attrib_location(prog, "a_pos");
    assert!(m_loc >= 0 && pos_loc >= 0, "missing attribute locations");
    let stride = (16 + 3) * 4;
    let positions = [[-1.0f32, -1.0, 0.0], [3.0, -1.0, 0.0], [-1.0, 3.0, 0.0]];
    let mut data = Vec::new();
    for position in positions {
        for col in 0..4 {
            for row in 0..4 {
                let value = if col == row { 1.0f32 } else { 0.0 };
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        for value in position {
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &data);
    for col in 0..4u32 {
        let loc = m_loc as u32 + col;
        ctx.vertex_attrib_pointer(loc, 4, constants::FLOAT, false, stride, col as usize * 16);
        ctx.enable_vertex_attrib_array(loc);
    }
    ctx.vertex_attrib_pointer(pos_loc as u32, 3, constants::FLOAT, false, stride, 64);
    ctx.enable_vertex_attrib_array(pos_loc as u32);
    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 0], "a_m[1] is column 1");
}

pub(super) fn bind_block(ctx: &mut GlContext, prog: u32, point: u32, data: &[f32]) -> u32 {
    let ubo = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    let bytes: Vec<u8> = data.iter().flat_map(|value| value.to_le_bytes()).collect();
    ctx.buffer_data(constants::UNIFORM_BUFFER, &bytes);
    let block = ctx.get_uniform_block_index(prog, "Block");
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, point, ubo);
    ctx.uniform_block_binding(prog, block, point);
    ubo
}

#[test]
fn std140_float_array_reads_the_std140_stride() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { float w[4]; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(w[1],0.0,0.0,1.0);}",
    );
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    let data = [
        0.25f32, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
    ];
    bind_block(&mut ctx, prog, 2, &data);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let off = fs_offset_of(&ctx, prog, "w");
    let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(fs[off], 0.25);
    assert_eq!(fs[off + 4], 0.5, "w[1] sits at the std140 stride");
    assert_eq!(fs[off + 8], 0.75);
    assert_eq!(fs[off + 12], 1.0);
}

#[test]
fn std140_vec3_array_reads_padded_elements() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { vec3 v[2]; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(v[1],1.0);}",
    );
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    let data = [1.0f32, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0];
    bind_block(&mut ctx, prog, 2, &data);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let off = fs_offset_of(&ctx, prog, "v");
    let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&fs[off..off + 3], &[1.0, 2.0, 3.0]);
    assert_eq!(
        &fs[off + 4..off + 7],
        &[4.0, 5.0, 6.0],
        "v[1] at the padded stride"
    );
}

#[test]
fn std140_mat3_reads_padded_columns() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { mat3 m; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(m[1],1.0);}",
    );
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    // Each std140 matrix column is padded to four floats.
    let data = [
        1.0f32, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0, 7.0, 8.0, 9.0, 0.0,
    ];
    bind_block(&mut ctx, prog, 2, &data);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let off = fs_offset_of(&ctx, prog, "m");
    let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&fs[off..off + 3], &[1.0, 2.0, 3.0]);
    assert_eq!(
        &fs[off + 4..off + 7],
        &[4.0, 5.0, 6.0],
        "column 1 is padded to 4"
    );
    assert_eq!(
        &fs[off + 8..off + 11],
        &[7.0, 8.0, 9.0],
        "column 2 is padded to 4"
    );
}

#[test]
fn bind_buffer_base_uses_the_live_size_after_growth() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
    );
    let ubo = ctx.create_buffer();
    let block = ctx.get_uniform_block_index(prog, "Block");
    // Bind the empty buffer first, then grow it, the wrapper pattern that used to fail.
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 3, ubo);
    ctx.uniform_block_binding(prog, block, 3);
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 0.0, 0.0, 1.0]));
    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let off = fs_offset_of(&ctx, prog, "tint");
    let fs = &ctx.programs.get(&prog).expect("program").fs_uniforms;
    assert_eq!(&fs[off..off + 4], &[1.0, 0.0, 0.0, 1.0]);
}

#[test]
fn uniform_block_members_have_no_location() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        ES3_VS,
        "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
    );
    assert_eq!(ctx.get_uniform_location(prog, "Block.tint"), -1);
}

#[test]
fn attached_texture_resize_refreshes_the_framebuffer() {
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
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    // Reallocate the attached level to 8x8; the FBO must follow.
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.viewport(0, 0, 8, 8);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let pixels = ctx.read_pixels(0, 0, 8, 8);
    let red = pixels
        .chunks_exact(4)
        .filter(|px| px == &[255, 0, 0, 255])
        .count();
    assert_eq!(red, 64, "the whole 8x8 attachment must render");
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    assert_eq!(ctx.textures.get(&tex).expect("texture").base_dims(), (8, 8));
}

#[test]
fn sub_image_survives_a_partial_draw() {
    let mut ctx = context(GlApi::WebGl1);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let green = [0u8, 255, 0, 255].repeat(4 * 4);
    // Attach the texture first, so the FBO shadow starts black and must follow the patch.
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        4,
        4,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &green,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    let mut verts = Vec::new();
    let quad = [
        (0.0f32, -1.0f32),
        (1.0, -1.0),
        (0.0, 1.0),
        (0.0, 1.0),
        (1.0, -1.0),
        (1.0, 1.0),
    ];
    for (x, y) in quad {
        verts.extend_from_slice(&x.to_le_bytes());
        verts.extend_from_slice(&y.to_le_bytes());
    }
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.use_program(prog);
    // Draw only the right half; the left-half sub-image must survive.
    ctx.draw_arrays(constants::TRIANGLES, 0, 6);
    // A sub-image yoffset of 0 is the GL bottom row, so the patch covers GL y 0..4.
    assert_eq!(ctx.read_pixels(1, 1, 1, 1), vec![0, 255, 0, 255]);
    assert_eq!(ctx.read_pixels(6, 1, 1, 1), vec![255, 0, 0, 255]);
}

#[test]
fn new_rejects_oversized_framebuffer_before_allocating() {
    let err = GlContext::new(ContextConfig {
        width: 4096,
        height: 4096,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    });
    assert!(
        err.is_err(),
        "4096x4096 RGBA8 + depth is 134 MiB, over the 32 MiB budget"
    );
}

#[test]
fn cube_map_storage_charges_all_six_faces() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 16,
        height: 16,
        api: GlApi::WebGl2,
        depth: true,
        max_memory_bytes: 4096,
        ..ContextConfig::default()
    })
    .expect("context");
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, tex);
    ctx.tex_storage_2d(constants::TEXTURE_CUBE_MAP, 4, constants::RGBA8, 8, 8);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
}

#[test]
fn tex_storage_huge_level_count_is_rejected_immediately() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_storage_2d(constants::TEXTURE_2D, i32::MAX, constants::RGBA8, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn draw_after_buffer_delete_is_invalid_operation() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0);}",
    );
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut verts = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        verts.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.delete_buffer(vbo);
    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn delete_texture_detaches_and_makes_fbo_incomplete() {
    let mut ctx = context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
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
    ctx.delete_texture(tex);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
    );
}

#[test]
fn mip_filter_without_chain_is_complete_attachment_but_samples_black() {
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
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        tex,
        0,
    );
    // Negative control: the default NEAREST filter is complete.
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    // A mipmapped render target without a chain is still a complete attachment.
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    // Sampling it before generateMipmap is incomplete, so it samples transparent black.
    ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
    let location = ctx.get_uniform_location(prog, "u_tex");
    ctx.uniform1i(location, 0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [0, 0, 0, 255]);
    // After generating the chain the texture is complete and samples red.
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
}

#[test]
fn incomplete_texture_samples_transparent_black() {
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
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::LINEAR_MIPMAP_LINEAR as i32,
    );
    let loc = ctx.get_uniform_location(prog, "u_tex");
    ctx.uniform1i(loc, 0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 0, 0, 255],
        "incomplete samples black"
    );
    // Negative control: a complete filter binds the texture and samples red.
    ctx.tex_parameteri(
        constants::TEXTURE_2D,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
}

#[test]
fn alpha_false_drawing_buffer_is_opaque() {
    let mut opaque = make_context(4, 4, GlApi::WebGl1, false, false, DEFAULT_MAX_MEMORY_BYTES);
    let mut alpha = make_context(4, 4, GlApi::WebGl1, false, true, DEFAULT_MAX_MEMORY_BYTES);
    opaque.clear(constants::COLOR_BUFFER_BIT);
    alpha.clear(constants::COLOR_BUFFER_BIT);
    assert_eq!(
        opaque.framebuffer_rgba8()[3],
        255,
        "alpha:false clears opaque"
    );
    assert_eq!(alpha.framebuffer_rgba8()[3], 0, "alpha:true keeps alpha");
    assert_ne!(opaque.framebuffer_rgba8(), alpha.framebuffer_rgba8());
}

#[test]
fn advertised_texture_size_is_allocatable() {
    let mut ctx = context(GlApi::WebGl1);
    let n = match ctx.get_parameter(constants::MAX_TEXTURE_SIZE) {
        ParameterValue::Int(value) => value as u32,
        other => panic!("unexpected MAX_TEXTURE_SIZE {other:?}"),
    };
    // 32 MiB leaves a 16 MiB half-budget, so the largest pow2 RGBA8 side is 2048.
    assert_eq!(n, 2048);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA,
        n as i32,
        n as i32,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn advertised_limits_are_pow2_and_report_alignments() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::MAX_TEXTURE_SIZE),
        ParameterValue::Int(2048)
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_RENDERBUFFER_SIZE),
        ParameterValue::Int(2048)
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_CUBE_MAP_TEXTURE_SIZE),
        ParameterValue::Int(2048)
    );
    assert_eq!(
        ctx.get_parameter(constants::MAX_VIEWPORT_DIMS),
        ParameterValue::Ints(vec![2048, 2048])
    );
    assert_eq!(
        ctx.get_parameter(constants::UNPACK_ALIGNMENT),
        ParameterValue::Int(4)
    );
    assert_eq!(
        ctx.get_parameter(constants::PACK_ALIGNMENT),
        ParameterValue::Int(4)
    );
}

#[test]
fn rasterizer_scratch_oom_sets_out_of_memory() {
    let budget = 5 * 1024 * 1024;
    let mut ctx = make_context(1024, 1024, GlApi::WebGl1, false, true, budget);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    // Every triangle spans the whole viewport, so the tile bins explode past the cap.
    let mut verts = Vec::new();
    let corners = [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0)];
    let count = 10_500usize;
    for i in 0..count {
        let (x, y) = corners[i % 3];
        verts.extend_from_slice(&x.to_le_bytes());
        verts.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.use_program(prog);
    let before = ctx.memory_used_bytes();
    ctx.draw_arrays(constants::TRIANGLE_STRIP, 0, count as i32);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(
        ctx.memory_used_bytes(),
        before,
        "rejected draw retains no scratch"
    );
}
