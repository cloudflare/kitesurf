// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 2 transform feedback capture, rasterizer discard, and query tests.

use super::*;

const TF_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
out float out_value;
void main() {
    out_value = a_in.x;
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}"#;

const TF_FS: &str = r#"#version 300 es
precision mediump float;
out vec4 color;
void main() { color = vec4(1.0); }"#;

fn link_tf(ctx: &mut GlContext, vs: &str, fs: &str, varyings: &[&str], buffer_mode: u32) -> u32 {
    let vs_id = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs_id, vs);
    assert!(
        ctx.compile_shader(vs_id),
        "vertex shader: {}",
        ctx.get_shader_info_log(vs_id)
    );
    let fs_id = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs_id, fs);
    assert!(
        ctx.compile_shader(fs_id),
        "fragment shader: {}",
        ctx.get_shader_info_log(fs_id)
    );
    let program = ctx.create_program();
    ctx.attach_shader(program, vs_id);
    ctx.attach_shader(program, fs_id);
    let names: Vec<String> = varyings.iter().map(|name| (*name).to_string()).collect();
    ctx.transform_feedback_varyings(program, names, buffer_mode);
    assert!(
        ctx.link_program(program),
        "link: {}",
        ctx.get_program_info_log(program)
    );
    program
}

fn zero_buffer(ctx: &mut GlContext, bytes: usize) -> u32 {
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, buffer);
    ctx.buffer_data_zeroed(constants::TRANSFORM_FEEDBACK_BUFFER, bytes);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, 0);
    buffer
}

fn read_bytes(ctx: &mut GlContext, buffer: u32, len: usize) -> Vec<u8> {
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, buffer);
    let mut out = vec![0u8; len];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut out);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, 0);
    out
}

fn read_floats(ctx: &mut GlContext, buffer: u32, count: usize) -> Vec<f32> {
    read_bytes(ctx, buffer, count * 4)
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

fn vec4_attrib(ctx: &mut GlContext, values: &[f32]) {
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let bytes: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 16, 0);
    ctx.enable_vertex_attrib_array(0);
}

fn begin_tf(ctx: &mut GlContext, program: u32, _mode: u32) -> u32 {
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.use_program(program);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, 0);
    tf
}

/// An unbound VAO referencing a transform feedback buffer must not block `bufferData`
/// on the transform feedback target, while the bound VAO still does.
#[test]
fn buffer_data_ignores_unbound_vao_references_to_transform_feedback_buffer() {
    let mut ctx = context(GlApi::WebGl2);
    let tf_buffer = ctx.create_buffer();
    let unbound_vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(unbound_vao);
    ctx.bind_buffer(constants::ARRAY_BUFFER, tf_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 16]);
    ctx.vertex_attrib_pointer(0, 4, constants::FLOAT, false, 0, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.bind_vertex_array(0);
    ctx.bind_buffer(constants::ARRAY_BUFFER, 0);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, tf_buffer);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, tf_buffer);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.buffer_data(constants::TRANSFORM_FEEDBACK_BUFFER, &[0u8; 16]);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "an unbound VAO reference must not block bufferData"
    );

    // Negative control: the same buffer referenced by the bound VAO is rejected.
    ctx.bind_vertex_array(unbound_vao);
    ctx.bind_buffer(constants::TRANSFORM_FEEDBACK_BUFFER, tf_buffer);
    ctx.buffer_data(constants::TRANSFORM_FEEDBACK_BUFFER, &[0u8; 16]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn captures_interleaved_points_from_a_tf_only_varying() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
out vec4 out_add;
out float out_mul;
void main() {
    out_add = a_in + vec4(1.0, 2.0, 3.0, 4.0);
    out_mul = a_in.x * 2.0;
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}"#;
    let prog = link_tf(
        &mut ctx,
        vs,
        TF_FS,
        &["out_add", "out_mul"],
        constants::INTERLEAVED_ATTRIBS,
    );
    vec4_attrib(&mut ctx, &[1.0, 2.0, 3.0, 4.0, 0.5, 1.5, 2.5, 3.5]);
    let out = zero_buffer(&mut ctx, 80);
    let tf = begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays(constants::POINTS, 0, 2);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    let values = read_floats(&mut ctx, out, 10);
    assert_eq!(
        values,
        vec![2.0, 4.0, 6.0, 8.0, 2.0, 1.5, 3.5, 5.5, 7.5, 1.0],
        "interleaved capture"
    );
    assert_eq!(
        ctx.get_parameter(constants::TRANSFORM_FEEDBACK_BINDING),
        ParameterValue::Int(tf as i32)
    );
}

#[test]
fn captures_every_primitive_mode_in_separate_mode() {
    let cases: [(u32, u32, &[f32]); 7] = [
        (constants::POINTS, constants::POINTS, &[1.0, 2.0, 3.0, 4.0]),
        (constants::LINES, constants::LINES, &[1.0, 2.0, 3.0, 4.0]),
        (
            constants::LINE_STRIP,
            constants::LINES,
            &[1.0, 2.0, 2.0, 3.0, 3.0, 4.0],
        ),
        (
            constants::LINE_LOOP,
            constants::LINES,
            &[1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 1.0],
        ),
        (constants::TRIANGLES, constants::TRIANGLES, &[1.0, 2.0, 3.0]),
        (
            constants::TRIANGLE_STRIP,
            constants::TRIANGLES,
            &[1.0, 2.0, 3.0, 3.0, 2.0, 4.0],
        ),
        (
            constants::TRIANGLE_FAN,
            constants::TRIANGLES,
            &[1.0, 2.0, 3.0, 1.0, 3.0, 4.0],
        ),
    ];
    for (draw_mode, begin_mode, expected) in cases {
        let mut ctx = context(GlApi::WebGl2);
        let prog = link_tf(
            &mut ctx,
            TF_VS,
            TF_FS,
            &["out_value"],
            constants::SEPARATE_ATTRIBS,
        );
        vec4_attrib(
            &mut ctx,
            &[
                1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0, 4.0, 0.0, 0.0, 1.0,
            ],
        );
        let out = zero_buffer(&mut ctx, 64);
        begin_tf(&mut ctx, prog, draw_mode);
        ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
        ctx.enable(constants::RASTERIZER_DISCARD);
        ctx.begin_transform_feedback(begin_mode);
        ctx.draw_arrays(draw_mode, 0, 4);
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "mode {draw_mode}");
        ctx.end_transform_feedback();
        let values = read_floats(&mut ctx, out, expected.len());
        assert_eq!(values, expected, "mode {draw_mode}");
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "mode {draw_mode}");
    }
}

#[test]
fn captures_integer_varyings_bit_exact() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
flat out int v_i;
flat out ivec4 v_iv;
flat out uint v_u;
void main() {
    v_i = int(a_in.x);
    v_iv = ivec4(a_in);
    v_u = uint(a_in.y);
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}"#;
    let prog = link_tf(
        &mut ctx,
        vs,
        TF_FS,
        &["v_i", "v_iv", "v_u"],
        constants::INTERLEAVED_ATTRIBS,
    );
    vec4_attrib(&mut ctx, &[-5.0, 7.0, 3.0, -2.0]);
    let out = zero_buffer(&mut ctx, 64);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    let bytes = read_bytes(&mut ctx, out, 24);
    let words: Vec<i32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| i32::from_le_bytes(*chunk))
        .collect();
    assert_eq!(words, vec![-5, -5, 7, 3, -2, 7]);
}

#[test]
fn too_small_buffer_rejects_the_whole_draw_and_capture_stops_on_whole_primitives() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    vec4_attrib(
        &mut ctx,
        &[
            1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0, 4.0, 0.0, 0.0, 1.0,
        ],
    );
    let out = zero_buffer(&mut ctx, 12);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 4);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.end_transform_feedback();
    assert_eq!(read_floats(&mut ctx, out, 3), vec![0.0, 0.0, 0.0]);

    // The capture helper itself keeps whole primitives only and stops at the full buffer.
    let layout = TfLayout {
        mode: TfBufferMode::Separate,
        varyings: vec![TfVaryingInfo {
            name: "out_value".to_string(),
            ty: constants::FLOAT,
            size: 1,
            clip_float: 5,
            components: 1,
            is_int: false,
        }],
        interleaved_floats: 1,
    };
    let mut tf = TfObject::default();
    tf.bindings[0] = TfBinding {
        buffer: out,
        offset: 0,
        size: None,
    };
    let clip: Vec<f32> = (0..4)
        .flat_map(|i| {
            let mut row = vec![0.0f32; 6];
            row[5] = (i + 1) as f32;
            row
        })
        .collect();
    let written = capture_primitives(
        &crate::gl::transform_feedback::TfStream {
            draw_mode: PrimitiveMode::Points,
            vertex_count: 4,
            instance_count: 1,
            clip_verts: &clip,
            clip_stride: 6,
        },
        &layout,
        &mut tf,
        &mut ctx.buffers,
    );
    assert_eq!(written, 3);
    assert_eq!(tf.write_offsets[0], 12);
    let values = read_floats(&mut ctx, out, 3);
    assert_eq!(values, vec![1.0, 2.0, 3.0]);
}

#[test]
fn rasterizer_discard_skips_draws_and_clears_while_capture_runs() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    let vs_full = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
out float out_value;
void main() {
    out_value = a_in.x;
    gl_Position = a_in;
}"#;
    let prog = {
        let old = prog;
        ctx.delete_program(old);
        link_tf(
            &mut ctx,
            vs_full,
            TF_FS,
            &["out_value"],
            constants::SEPARATE_ATTRIBS,
        )
    };
    vec4_attrib(
        &mut ctx,
        &[
            -1.0, -1.0, 0.0, 1.0, 1.0, -1.0, 0.0, 1.0, -1.0, 1.0, 0.0, 1.0,
        ],
    );
    let out = zero_buffer(&mut ctx, 16);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.clear_color(0.0, 0.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.clear_color(1.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.clear_bufferfv(constants::COLOR, 0, &[1.0, 0.0, 0.0, 1.0]);
    assert_eq!(
        ctx.read_pixels(4, 4, 1, 1),
        vec![0, 0, 255, 255],
        "discarded clear must not touch color"
    );
    ctx.begin_transform_feedback(constants::TRIANGLES);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        ctx.read_pixels(4, 4, 1, 1),
        vec![0, 0, 255, 255],
        "discarded draw must not touch color"
    );
    let values = read_floats(&mut ctx, out, 3);
    assert_eq!(values, vec![-1.0, 1.0, -1.0]);
}

#[test]
fn pause_resume_and_validation_errors_follow_transform_feedback_rules() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    let other = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    vec4_attrib(
        &mut ctx,
        &[1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0],
    );
    let out = zero_buffer(&mut ctx, 64);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(
        ctx.get_parameter(constants::TRANSFORM_FEEDBACK_ACTIVE),
        ParameterValue::Bool(true)
    );
    assert_eq!(
        ctx.get_parameter(constants::TRANSFORM_FEEDBACK_PAUSED),
        ParameterValue::Bool(false)
    );

    // Incompatible draw mode, indexed draws and program switches reject while active.
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_elements(constants::POINTS, 1, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.use_program(other);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    assert_eq!(ctx.current_program, Some(prog));
    ctx.link_program(prog);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.pause_transform_feedback();
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.get_parameter(constants::TRANSFORM_FEEDBACK_PAUSED),
        ParameterValue::Bool(true)
    );
    ctx.pause_transform_feedback();
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.resume_transform_feedback();
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.resume_transform_feedback();
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.end_transform_feedback();
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.use_program(other);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn begin_requires_bindings_and_distinct_buffers_and_reflects_varyings() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_VARYINGS),
        Some(1)
    );
    assert_eq!(
        ctx.get_program_parameter(prog, constants::TRANSFORM_FEEDBACK_BUFFER_MODE),
        Some(constants::SEPARATE_ATTRIBS as i32)
    );
    let (name, ty, size) = ctx
        .get_transform_feedback_varying(prog, 0)
        .expect("varying");
    assert_eq!(
        (name.as_str(), ty, size),
        ("out_value", constants::FLOAT, 1)
    );
    assert_eq!(ctx.get_transform_feedback_varying(prog, 1), None);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.use_program(prog);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION, "no buffer");

    let buffer = zero_buffer(&mut ctx, 64);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, buffer);
    // Two indexed slots holding one buffer is rejected at begin.
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 1, buffer);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 1, 0);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();

    // A program with no varyings cannot begin transform feedback.
    let empty = link_tf(&mut ctx, TF_VS, TF_FS, &[], constants::SEPARATE_ATTRIBS);
    ctx.use_program(empty);
    ctx.begin_transform_feedback(constants::POINTS);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, 0);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_BINDING, 0),
        ParameterValue::Int(0)
    );
    ctx.bind_buffer_range(constants::TRANSFORM_FEEDBACK_BUFFER, 0, buffer, 8, 16);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_START, 0),
        ParameterValue::Int(8)
    );
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_SIZE, 0),
        ParameterValue::Int(16)
    );
}

#[test]
fn transform_feedback_queries_and_occlusion_queries_report_results() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    vec4_attrib(
        &mut ctx,
        &[
            -1.0, -1.0, 0.0, 1.0, 1.0, -1.0, 0.0, 1.0, -1.0, 1.0, 0.0, 1.0,
        ],
    );
    let out = zero_buffer(&mut ctx, 64);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    let vs_full = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
out float out_value;
void main() {
    out_value = a_in.x;
    gl_Position = a_in;
}"#;
    let full_prog = link_tf(
        &mut ctx,
        vs_full,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    ctx.use_program(full_prog);
    ctx.begin_transform_feedback(constants::TRIANGLES);
    ctx.begin_query(constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.end_query(constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(
        ctx.query_result(constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN),
        1
    );
    ctx.end_transform_feedback();

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.begin_query(constants::ANY_SAMPLES_PASSED);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.end_query(constants::ANY_SAMPLES_PASSED);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.query_result(constants::ANY_SAMPLES_PASSED), 1);

    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_query(constants::ANY_SAMPLES_PASSED);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.end_query(constants::ANY_SAMPLES_PASSED);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.query_result(constants::ANY_SAMPLES_PASSED), 0);
}

#[test]
fn captures_position_point_size_and_array_element_varyings() {
    let mut ctx = context(GlApi::WebGl2);
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec4 a_in;
out vec2 v_arr[3];
void main() {
    v_arr[0] = vec2(1.0, 2.0);
    v_arr[1] = vec2(3.0, 4.0);
    v_arr[2] = vec2(5.0, 6.0);
    gl_Position = a_in;
    gl_PointSize = a_in.x + 2.0;
}"#;
    let prog = link_tf(
        &mut ctx,
        vs,
        TF_FS,
        &["gl_Position", "gl_PointSize", "v_arr[1]"],
        constants::INTERLEAVED_ATTRIBS,
    );
    vec4_attrib(&mut ctx, &[0.5, -0.25, 0.75, 1.0]);
    let out = zero_buffer(&mut ctx, 64);
    begin_tf(&mut ctx, prog, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.enable(constants::RASTERIZER_DISCARD);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    let values = read_floats(&mut ctx, out, 7);
    assert_eq!(values, vec![0.5, -0.25, 0.75, 1.0, 2.5, 3.0, 4.0]);

    let whole = link_tf(
        &mut ctx,
        vs,
        TF_FS,
        &["v_arr"],
        constants::INTERLEAVED_ATTRIBS,
    );
    let out2 = zero_buffer(&mut ctx, 64);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    begin_tf(&mut ctx, whole, constants::POINTS);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out2);
    ctx.begin_transform_feedback(constants::POINTS);
    ctx.draw_arrays(constants::POINTS, 0, 1);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.end_transform_feedback();
    assert_eq!(
        read_floats(&mut ctx, out2, 6),
        vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    );
}

#[test]
fn active_tf_blocks_buffer_use_and_unbound_delete_keeps_the_buffer_alive() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link_tf(
        &mut ctx,
        TF_VS,
        TF_FS,
        &["out_value"],
        constants::SEPARATE_ATTRIBS,
    );
    let out = zero_buffer(&mut ctx, 16);
    let tf = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf);
    ctx.use_program(prog);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, out);
    ctx.begin_transform_feedback(constants::POINTS);
    let mut bytes = [0u8; 4];
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.buffer_data(constants::TRANSFORM_FEEDBACK_BUFFER, &[0u8; 4]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.end_transform_feedback();
    ctx.get_buffer_sub_data(constants::TRANSFORM_FEEDBACK_BUFFER, 0, &mut bytes);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.delete_buffer(out);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_BINDING, 0),
        ParameterValue::Int(0)
    );
    assert!(!ctx.buffers.contains_key(&out));

    let held = zero_buffer(&mut ctx, 16);
    let tf2 = ctx.create_transform_feedback();
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf2);
    ctx.bind_buffer_base(constants::TRANSFORM_FEEDBACK_BUFFER, 0, held);
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, 0);
    ctx.delete_buffer(held);
    assert!(ctx.buffers.contains_key(&held));
    ctx.bind_transform_feedback(constants::TRANSFORM_FEEDBACK, tf2);
    assert_eq!(
        ctx.get_indexed_parameter(constants::TRANSFORM_FEEDBACK_BUFFER_BINDING, 0),
        ParameterValue::Int(held as i32)
    );
    ctx.delete_transform_feedback(tf2);
    assert!(!ctx.buffers.contains_key(&held));
}
