// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::plan::BindOp;
use super::*;
use crate::math::Lane16;
use crate::shader::compile_and_link;
use crate::shader::ir::{vert_out, GlApi, NullSampler, MAX_VARYING_SLOTS};
use crate::shader::vm::{ShaderVm, VertexBuiltins};

const FS: &str = r#"
        precision mediump float;
        varying vec2 v_uv;
        void main() { gl_FragColor = vec4(v_uv, 0.0, 1.0); }
    "#;

const FS_CHAIN: &str = r#"
        precision mediump float;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() { gl_FragColor = vec4(normalize(v_normal), v_uv.x); }
    "#;

const FS_SCALED: &str = r#"
        precision mediump float;
        varying vec2 v_scaled;
        void main() { gl_FragColor = vec4(v_scaled, 0.0, 1.0); }
    "#;

const FS_PLAIN: &str = r#"
        precision mediump float;
        uniform vec4 u_tint;
        void main() { gl_FragColor = u_tint; }
    "#;

fn program_with(vs: &str, fs: &str, attribs: &[(&str, u32)]) -> crate::shader::CompiledProgram {
    let bound: Vec<(String, u32)> = attribs
        .iter()
        .map(|(name, loc)| ((*name).to_string(), *loc))
        .collect();
    compile_and_link(vs, fs, GlApi::WebGl1, &bound).expect("compile_and_link")
}

fn program(vs: &str, attribs: &[(&str, u32)]) -> crate::shader::CompiledProgram {
    program_with(vs, FS, attribs)
}

/// Runs both stages on the same attribute lanes and compares every output slot.
fn compare(prog: &crate::shader::CompiledProgram, uniforms: &[f32], inputs: &[Lane16; 64]) {
    compare_with_mask(prog, uniforms, 0, inputs);
}

/// Same as `compare`, binding `instance_mask`'s slots as one instance's constants.
fn compare_with_mask(
    prog: &crate::shader::CompiledProgram,
    uniforms: &[f32],
    instance_mask: u64,
    inputs: &[Lane16; 64],
) {
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut vm = ShaderVm::new();
    vm.init_draw(&prog.vs, uniforms, &NullSampler);
    let mut expected = vec![Lane16::zero(); slots];
    let builtins = VertexBuiltins {
        vertex_id: Lane16::zero(),
        instance_id: Lane16::zero(),
    };
    vm.exec_vertex(
        &prog.vs,
        uniforms,
        &NullSampler,
        &builtins,
        inputs,
        &mut expected,
    );

    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let mut plan = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), uniforms, instance_mask)
        .expect("plan");
    // A per-instance coefficient binds from the lanes the instance attributes hold.
    plan.bind_lanes(inputs);
    // A stale value in a slot the plan never writes must not survive a batch.
    let mut actual = vec![Lane16::splat_f32(7.0); slots];
    plan.exec_16(inputs, &mut actual);

    for (slot, (want, got)) in expected.iter().zip(&actual).enumerate() {
        let (want, got) = (want.to_array(), got.to_array());
        for lane in 0..16 {
            let delta = (want[lane] - got[lane]).abs();
            assert!(
                delta <= 1e-5 * want[lane].abs().max(1.0),
                "slot {slot} lane {lane}: {} vs {}",
                want[lane],
                got[lane]
            );
        }
    }
}

/// Attribute lanes for one batch: distinct positions, normals and uvs per lane.
fn inputs() -> [Lane16; 64] {
    let mut inputs = [Lane16::zero(); 64];
    for (slot, input) in inputs.iter_mut().enumerate().take(12) {
        let values: [f32; 16] =
            core::array::from_fn(|lane| (lane as f32) * 0.11 + (slot as f32) * 0.37 - 1.5);
        *input = Lane16::from_array(values);
    }
    inputs
}

/// Distinct per-lane values across every attribute slot, for shaders past slot 11.
fn full_inputs() -> [Lane16; 64] {
    let mut inputs = [Lane16::zero(); 64];
    for (slot, input) in inputs.iter_mut().enumerate() {
        let values: [f32; 16] =
            core::array::from_fn(|lane| ((lane * 17 + slot * 31) % 97) as f32 * 0.031 - 1.5);
        *input = Lane16::from_array(values);
    }
    inputs
}

/// `inputs()` with every slot in `instance_mask` held constant across the batch, as a
/// `divisor > 0` attribute is for one instance.
fn instanced_inputs(instance_mask: u64) -> [Lane16; 64] {
    let mut lanes = inputs();
    for (slot, input) in lanes.iter_mut().enumerate() {
        if instance_mask & (1u64 << slot) != 0 {
            *input = Lane16::splat_f32(slot as f32 * 0.37 - 1.5);
        }
    }
    lanes
}

fn uniform_array(prog: &crate::shader::CompiledProgram, values: &[(&str, &[f32])]) -> Vec<f32> {
    let mut uniforms = vec![0.0f32; prog.vs_uniform_f32s as usize];
    for (name, matrix) in values {
        let found = prog
            .uniforms
            .iter()
            .find(|u| u.name == *name)
            .expect("uniform");
        let offset = found.vs_offset.expect("vs offset") as usize;
        uniforms[offset..offset + matrix.len()].copy_from_slice(matrix);
    }
    uniforms
}

fn identity() -> [f32; 16] {
    let mut m = [0.0f32; 16];
    for (index, slot) in m.iter_mut().enumerate() {
        *slot = f32::from(index % 5 == 0);
    }
    m
}

fn rotation() -> [f32; 16] {
    let (sin, cos) = 0.6f32.sin_cos();
    let mut m = identity();
    m[5] = cos;
    m[6] = sin;
    m[9] = -sin;
    m[10] = cos;
    m[12] = 1.25;
    m[13] = -0.5;
    m[14] = 2.75;
    m
}

const CHAIN_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_proj;
        uniform mat4 u_view;
        uniform mat4 u_model;
        uniform mat3 u_normal_mat;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            v_normal = normalize(u_normal_mat * a_normal);
            v_uv = a_uv;
            gl_Position = u_proj * (u_view * (u_model * vec4(a_pos, 1.0)));
        }
    "#;

#[test]
fn affine_matrix_chain_collapses_to_one_dot_product_per_component() {
    let prog = program_with(
        CHAIN_VS,
        FS_CHAIN,
        &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("affine chain matches");
    let uniforms = uniform_array(
        &prog,
        &[
            ("u_proj", &rotation()),
            ("u_view", &rotation()),
            ("u_model", &rotation()),
            (
                "u_normal_mat",
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            ),
        ],
    );
    let plan = kernel.prepare(&uniforms).expect("plan");
    // Four `gl_Position` components, three `v_normal`, two `v_uv`: each is one FMA per
    // attribute plus a start and a store, far below the wide stream's op count.
    assert!(plan.step_count() <= 44, "steps: {}", plan.step_count());
    assert!(kernel.op_count() >= plan.step_count() / 2);
    compare(&prog, &uniforms, &inputs());
}

#[test]
fn affine_chain_tracks_every_uniform_value() {
    let prog = program_with(
        CHAIN_VS,
        FS_CHAIN,
        &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let mut seen = Vec::new();
    for scale in [0.0f32, 1.0, -2.5, 1e-6] {
        let mut model = rotation();
        for slot in model.iter_mut() {
            *slot *= scale;
        }
        let uniforms = uniform_array(
            &prog,
            &[
                ("u_proj", &rotation()),
                ("u_view", &identity()),
                ("u_model", &model),
                (
                    "u_normal_mat",
                    &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                ),
            ],
        );
        compare(&prog, &uniforms, &inputs());
        seen.push(kernel.prepare(&uniforms).expect("plan").step_count());
    }
    // The shape depends on the op stream, never on a uniform value.
    assert!(
        seen.windows(2).all(|pair| pair[0] == pair[1]),
        "steps: {seen:?}"
    );
}

const INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec2 a_offset;
        attribute vec2 a_uv;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            v_uv = a_uv;
            gl_Position = u_vp * vec4(a_pos.xy + a_offset, a_pos.z, 1.0);
        }
    "#;

#[test]
fn per_instance_offset_attribute_is_affine() {
    let prog = program(INSTANCED_VS, &[("a_pos", 0), ("a_offset", 1), ("a_uv", 2)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("instanced offset matches");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    // Two position components per output component: `a_pos` and `a_offset`, no product.
    assert!(plan.step_count() <= 36, "steps: {}", plan.step_count());
    compare(&prog, &uniforms, &inputs());
}

const BILINEAR_VS: &str = r#"
        precision highp float;
        attribute vec4 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            v_uv = a_pos.xy;
            gl_Position = u_vp * a_instance * a_pos;
        }
    "#;

/// The scalar slots `attribute mat4 a_instance` occupies at location 1.
const INSTANCE_MATRIX_MASK: u64 = 0xffff << 4;

#[test]
fn instance_matrix_attribute_folds_into_per_instance_coefficients() {
    // `u_vp * a_instance * a_pos` multiplies two attribute slots, but `a_instance` is
    // `divisor > 0`, so it is one value per instance: folding it into coefficients bound
    // once per instance leaves no bilinear step at all.
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("instance matrix matches");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let mut scratch = VsFastScratch::default();
    let plan = kernel
        .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
        .expect("plan");
    assert!(
        plan.uses_instance_attributes(),
        "the instance matrix must bind per instance"
    );
    // Four `gl_Position` components over four `a_pos` terms plus a start and a store.
    assert!(plan.step_count() <= 48, "steps: {}", plan.step_count());
    compare_with_mask(
        &prog,
        &uniforms,
        INSTANCE_MATRIX_MASK,
        &instanced_inputs(INSTANCE_MATRIX_MASK),
    );
}

#[test]
fn unmarked_matrix_attribute_stays_per_vertex() {
    // Negative control: the same stage drawn without `divisor > 0` reads a different
    // matrix per vertex, so nothing may be bound per instance and the VM keeps the draw.
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let mut scratch = VsFastScratch::default();
    assert!(
        kernel
            .prepare_with_scratch(&mut scratch, &uniforms, 0)
            .is_none(),
        "a per-vertex matrix must expand past the plan's term cap"
    );
}

const INSTANCED_MVP_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_proj;
        uniform mat4 u_view;
        varying vec3 v_normal;
        void main() {
            gl_Position = u_proj * u_view * a_instance * vec4(a_pos, 1.0);
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
        }
    "#;

const FS_NORMAL: &str = r#"
        precision mediump float;
        varying vec3 v_normal;
        void main() { gl_FragColor = vec4(normalize(v_normal), 1.0); }
    "#;

#[test]
fn instanced_model_view_projection_folds_once_per_instance() {
    let prog = program_with(
        INSTANCED_MVP_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("instanced stage matches");
    let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
    // `a_instance` sits at location 2, so its sixteen scalars start at slot 8.
    const MASK: u64 = 0xffff << 8;
    let mut scratch = VsFastScratch::default();
    let plan = kernel
        .prepare_with_scratch(&mut scratch, &uniforms, MASK)
        .expect("plan");
    assert!(plan.uses_instance_attributes());
    // Four `gl_Position` components over three position terms and three `v_normal`
    // components over three normal terms: a start, three FMAs and a store each.
    assert!(plan.step_count() <= 36, "steps: {}", plan.step_count());
    compare_with_mask(&prog, &uniforms, MASK, &instanced_inputs(MASK));
}

#[test]
fn instance_coefficients_rebind_per_instance() {
    // The same plan serves every instance, so binding must replace the folded matrix.
    let prog = program_with(
        INSTANCED_MVP_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
    const MASK: u64 = 0xffff << 8;
    let mut scratch = VsFastScratch::default();
    let mut plan = kernel
        .prepare_with_scratch(&mut scratch, &uniforms, MASK)
        .expect("plan");
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut outputs = vec![Lane16::zero(); slots];
    let lanes = instanced_inputs(MASK);
    let mut seen = Vec::new();
    for scale in [0.5f32, 1.0, 3.0] {
        let mut bound = lanes;
        for (slot, input) in bound.iter_mut().enumerate() {
            if MASK & (1u64 << slot) != 0 {
                *input = input.mul(Lane16::splat_f32(scale));
            }
        }
        plan.bind_lanes(&bound);
        plan.exec_16(&bound, &mut outputs);
        seen.push(outputs[3].to_array()[0]);
    }
    assert!(
        seen.windows(2).all(|pair| pair[0] != pair[1]),
        "unbound: {seen:?}"
    );
}

#[test]
fn cross_with_attribute_operands_matches_the_vm_bit_for_bit() {
    const FS_CROSS: &str = r#"
        precision highp float;
        varying vec3 v_cross;
        void main() { gl_FragColor = vec4(v_cross, 1.0); }
    "#;
    const VS_CROSS: &str = r#"
        precision highp float;
        attribute vec3 a;
        attribute vec3 b;
        varying vec3 v_cross;
        void main() {
            v_cross = cross(a, b);
            gl_Position = vec4(a, 1.0);
        }
    "#;
    let prog = program_with(VS_CROSS, FS_CROSS, &[("a", 0), ("b", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel detects cross");
    let uniforms = uniform_array(&prog, &[]);
    let plan = kernel.prepare(&uniforms).expect("plan prepares cross");
    let mut inputs = [Lane16::zero(); 64];
    inputs[0] = Lane16::from_array(core::array::from_fn(|l| l as f32 * 0.37 - 2.0));
    inputs[1] = Lane16::from_array(core::array::from_fn(|l| l as f32 * -0.21 + 1.5));
    inputs[2] = Lane16::from_array(core::array::from_fn(|l| l as f32 * 0.13 - 0.7));
    inputs[3] = Lane16::from_array(core::array::from_fn(|l| l as f32 * 0.29 + 0.4));
    inputs[4] = Lane16::from_array(core::array::from_fn(|l| l as f32 * -0.41 - 1.1));
    inputs[5] = Lane16::from_array(core::array::from_fn(|l| l as f32 * 0.17 + 2.2));
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut vm = ShaderVm::new();
    vm.init_draw(&prog.vs, &uniforms, &NullSampler);
    let mut expected = vec![Lane16::zero(); slots];
    let builtins = VertexBuiltins {
        vertex_id: Lane16::zero(),
        instance_id: Lane16::zero(),
    };
    vm.exec_vertex(
        &prog.vs,
        &uniforms,
        &NullSampler,
        &builtins,
        &inputs,
        &mut expected,
    );
    let mut actual = vec![Lane16::zero(); slots];
    plan.exec_16(&inputs, &mut actual);
    for slot in 0..slots {
        let want = expected[slot].to_array();
        let got = actual[slot].to_array();
        for lane in 0..16 {
            assert_eq!(
                want[lane].to_bits(),
                got[lane].to_bits(),
                "slot {slot} lane {lane}: {} vs {}",
                want[lane],
                got[lane]
            );
        }
    }
}

#[test]
fn narrow_bilinear_product_matches_the_vm() {
    const VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            attribute vec2 a_scale;
            varying vec2 v_scaled;
            void main() {
                v_scaled = a_pos.xy * a_scale;
                gl_Position = vec4(a_pos, 1.0);
            }
        "#;
    let prog = program_with(VS, FS_SCALED, &[("a_pos", 0), ("a_scale", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("narrow product matches");
    let uniforms = uniform_array(&prog, &[]);
    assert!(kernel.prepare(&uniforms).is_some());
    compare(&prog, &uniforms, &inputs());
}

#[test]
fn non_finite_uniforms_fall_back_to_the_vm() {
    let prog = program(CHAIN_VS, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let mut uniforms = uniform_array(&prog, &[("u_proj", &identity())]);
    uniforms[0] = f32::NAN;
    assert!(kernel.prepare(&uniforms).is_none());
    uniforms[0] = f32::INFINITY;
    assert!(kernel.prepare(&uniforms).is_none());
}

#[test]
fn non_affine_and_control_flow_stages_are_rejected() {
    const BEND_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            attribute vec2 a_uv;
            attribute vec2 a_aux;
            void main() {
                gl_Position = vec4(a_pos.x, sin(a_pos.x * a_uv.x * a_aux.x), a_pos.z, 1.0);
            }
        "#;
    const BRANCH_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            uniform float u_bend;
            void main() {
                vec3 p = a_pos;
                if (u_bend > 0.5) { p.y += 1.0; }
                gl_Position = vec4(p, 1.0);
            }
        "#;
    const FETCH_VS: &str = r#"
            precision highp float;
            attribute vec2 a_uv;
            uniform sampler2D u_tex;
            void main() { gl_Position = texture2D(u_tex, a_uv); }
        "#;
    const INSTANCE_ID_VS: &str = r#"#version 300 es
            precision highp float;
            in vec3 a_pos;
            void main() { gl_Position = vec4(a_pos * float(gl_InstanceID), 1.0); }
        "#;
    for (source, attribs) in [
        (BEND_VS, vec![("a_pos", 0), ("a_uv", 1), ("a_aux", 2)]),
        (BRANCH_VS, vec![("a_pos", 0)]),
        (FETCH_VS, vec![("a_uv", 0)]),
    ] {
        let prog = program_with(source, FS_PLAIN, &attribs);
        assert!(
            VsFastKernel::detect(&prog.vs).is_none(),
            "accepted: {source}"
        );
    }
    let api = compile_and_link(
        INSTANCE_ID_VS,
        r#"#version 300 es
                precision mediump float;
                out vec4 c;
                void main() { c = vec4(1.0); }
            "#,
        GlApi::WebGl2,
        &[("a_pos".to_string(), 0)],
    )
    .expect("compile");
    assert!(
        VsFastKernel::detect(&api.vs).is_none(),
        "gl_InstanceID must fall back"
    );
}

const INT_VARYING_FS: &str = r#"#version 300 es
        precision mediump float;
        flat in int v_out;
        out vec4 fragColor;
        void main() { fragColor = vec4(float(v_out), 0.0, 0.0, 1.0); }
    "#;

#[test]
fn integer_attribute_or_uniform_stages_stay_on_the_vm() {
    let attrib_vs = r#"#version 300 es
        precision highp float;
        in highp int a_in;
        flat out highp int v_out;
        void main() {
            v_out = a_in;
            gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
        }
    "#;
    let prog = compile_and_link(
        attrib_vs,
        INT_VARYING_FS,
        GlApi::WebGl2,
        &[("a_in".to_string(), 0)],
    )
    .expect("int attribute compile");
    assert!(
        VsFastKernel::detect(&prog.vs).is_none(),
        "an integer attribute must stay on the VM"
    );

    let uniform_vs = r#"#version 300 es
        precision highp float;
        uniform int u_k;
        flat out highp int v_out;
        void main() {
            v_out = u_k;
            gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
        }
    "#;
    let prog = compile_and_link(uniform_vs, INT_VARYING_FS, GlApi::WebGl2, &[])
        .expect("int uniform compile");
    assert!(
        VsFastKernel::detect(&prog.vs).is_none(),
        "an integer uniform must stay on the VM"
    );

    let constant_vs = r#"#version 300 es
        precision highp float;
        in vec3 a_pos;
        flat out int v_out;
        void main() {
            v_out = 1;
            gl_Position = vec4(a_pos, 1.0);
        }
    "#;
    let prog = compile_and_link(
        constant_vs,
        INT_VARYING_FS,
        GlApi::WebGl2,
        &[("a_pos".to_string(), 0)],
    )
    .expect("constant int varying compile");
    assert!(
        VsFastKernel::detect(&prog.vs).is_none(),
        "a float-evaluated integer varying must stay on the VM"
    );
}

#[test]
fn attribute_free_stage_is_a_constant_position() {
    const VS: &str = r#"
            precision highp float;
            uniform mat4 u_mvp;
            uniform vec4 u_pos;
            varying vec2 v_uv;
            void main() {
                v_uv = vec2(0.25, 0.5);
                gl_Position = u_mvp * u_pos;
            }
        "#;
    let prog = program(VS, &[]);
    assert!(
        VsFastKernel::detect(&prog.vs).is_some(),
        "uniform-only stage matches"
    );
    let uniforms = uniform_array(
        &prog,
        &[("u_mvp", &rotation()), ("u_pos", &[1.0, 2.0, 3.0, 1.0])],
    );
    compare(&prog, &uniforms, &inputs());
    assert!(prog.total_varying_slots as usize <= MAX_VARYING_SLOTS);
}

#[test]
fn unwritten_slots_are_cleared_between_batches() {
    const VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            varying vec2 v_uv;
            void main() { v_uv = a_pos.xy; gl_Position = vec4(a_pos, 1.0); }
        "#;
    let prog = program(VS, &[("a_pos", 0)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let plan = kernel.prepare(&uniform_array(&prog, &[])).expect("plan");
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut outputs = vec![Lane16::splat_f32(3.0); slots + 4];
    plan.exec_16(&inputs(), &mut outputs);
    // `gl_PointSize` is never written, so it must read back as the VM leaves it: zero.
    assert_eq!(outputs[vert_out::POINT_SIZE as usize].to_array(), [0.0; 16]);
    assert_eq!(outputs[slots + 3].to_array(), [0.0; 16]);
    assert_ne!(outputs[0].to_array(), [0.0; 16]);
    let mut long = vec![Lane16::splat_f32(3.0); 70];
    plan.exec_16(&inputs(), &mut long);
    assert_eq!(long[vert_out::POINT_SIZE as usize].to_array(), [0.0; 16]);
    assert_eq!(long[69].to_array(), [0.0; 16]);
    assert_ne!(long[0].to_array(), [0.0; 16]);
}

const AFFINE_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_proj;
        uniform mat4 u_model;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            v_normal = (u_model * vec4(a_normal, 0.0)).xyz;
            v_uv = a_uv;
            gl_Position = u_proj * (u_model * vec4(a_pos, 1.0));
        }
    "#;

#[test]
fn pure_affine_rows_match_step_evaluation_bits() {
    let prog = program_with(AFFINE_VS, FS, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_model", &rotation())]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert!(
        plan.pure_affine,
        "an affine stage must take the flat row evaluator"
    );
    assert!(!plan.affine_rows.is_empty(), "flat affine rows missing");
    let inputs = inputs();
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut flat = vec![Lane16::splat_f32(5.0); slots];
    let mut stepped = vec![Lane16::splat_f32(5.0); slots];
    plan.exec_16(&inputs, &mut flat);
    for (slot, out) in stepped.iter_mut().enumerate() {
        if slot >= 128 || plan.written & (1u128 << slot) == 0 {
            *out = Lane16::zero();
        }
    }
    plan.exec_16_general(&inputs, &mut stepped);
    for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "slot {slot} differs from the step sequence"
        );
    }
    compare(&prog, &uniforms, &inputs);
}

#[test]
fn norm_groups_match_step_evaluation_bits() {
    let prog = program_with(
        CHAIN_VS,
        FS_CHAIN,
        &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(
        &prog,
        &[
            ("u_proj", &rotation()),
            ("u_view", &rotation()),
            ("u_model", &rotation()),
            (
                "u_normal_mat",
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            ),
        ],
    );
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert!(
        plan.pure_affine,
        "a normalize stage must take the flat evaluator"
    );
    assert!(!plan.norm_groups.is_empty(), "norm groups missing");
    let inputs = inputs();
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut flat = vec![Lane16::splat_f32(5.0); slots];
    let mut stepped = vec![Lane16::splat_f32(5.0); slots];
    plan.exec_16(&inputs, &mut flat);
    for (slot, out) in stepped.iter_mut().enumerate() {
        if slot >= 128 || plan.written & (1u128 << slot) == 0 {
            *out = Lane16::zero();
        }
    }
    plan.exec_16_general(&inputs, &mut stepped);
    for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "slot {slot} differs from the step sequence"
        );
    }
    compare(&prog, &uniforms, &inputs);
}

const WIDE_AFFINE_VS: &str = r#"
        precision highp float;
        attribute vec2 a0;
        attribute vec2 a1;
        attribute vec2 a2;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            float x = a0.x + a1.x + a2.x + a0.y + a1.y + a2.y;
            v_uv = a0;
            gl_Position = u_vp * vec4(x, a0.x, a0.y, 1.0);
        }
    "#;

#[test]
fn affine_rows_over_four_terms_match_the_step_sequence() {
    let prog = program_with(WIDE_AFFINE_VS, FS, &[("a0", 0), ("a1", 1), ("a2", 2)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert!(
        plan.pure_affine,
        "the wide affine stage must take the flat path"
    );
    assert!(
        plan.affine_long_rows
            .iter()
            .any(|row| usize::from(row.len) > AFFINE_INLINE_TERMS),
        "expected a row with more than {AFFINE_INLINE_TERMS} terms"
    );
    assert!(
        !plan.affine_terms.is_empty(),
        "overflow terms were not stored"
    );
    let inputs = inputs();
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut flat = vec![Lane16::zero(); slots];
    let mut stepped = vec![Lane16::zero(); slots];
    plan.exec_16(&inputs, &mut flat);
    plan.exec_16_general(&inputs, &mut stepped);
    for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "slot {slot} differs from the step sequence"
        );
    }
    compare(&prog, &uniforms, &inputs);
}

#[test]
fn uniform_batch_cache_invalidates_on_non_uniform_and_change() {
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let mut plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    assert!(
        plan.pure_affine,
        "the folded instance matrix plan is pure affine"
    );
    assert!(
        !plan.inst_slots.is_empty(),
        "instance slots were not collected"
    );
    assert!(
        !plan.cache_valid,
        "a fresh plan has no cached uniform batch"
    );
    let uniform_batch = instanced_inputs(INSTANCE_MATRIX_MASK);
    plan.bind_lanes(&uniform_batch);
    assert!(
        plan.cache_valid,
        "a uniform batch must cache its coefficients"
    );
    let cached = plan.coefs.clone();
    plan.bind_lanes(&uniform_batch);
    assert!(plan.cache_valid, "a repeated uniform batch stays cached");
    for (index, (a, b)) in plan.coefs.iter().zip(&cached).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "cached coefficient {index} changed"
        );
    }
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut flat = vec![Lane16::zero(); slots];
    let mut stepped = vec![Lane16::zero(); slots];
    plan.exec_16(&uniform_batch, &mut flat);
    plan.exec_16_general(&uniform_batch, &mut stepped);
    for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "instanced slot {slot} differs from the step sequence"
        );
    }
    // A non-uniform batch must drop the cache and bind every lane separately.
    let mixed = inputs();
    plan.bind_lanes(&mixed);
    assert!(
        !plan.cache_valid,
        "a non-uniform batch must invalidate the cache"
    );
    let mut got = vec![Lane16::zero(); slots];
    plan.exec_16(&mixed, &mut got);
    let mut fresh = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    fresh.bind_lanes(&mixed);
    let mut want = vec![Lane16::zero(); slots];
    fresh.exec_16(&mixed, &mut want);
    for (slot, (a, b)) in got.iter().zip(&want).enumerate() {
        assert_eq!(
            a.to_array().map(f32::to_bits),
            b.to_array().map(f32::to_bits),
            "slot {slot} differs after a mixed batch"
        );
    }
    // A changed uniform batch recomputes and caches its new coefficients.
    let mut changed = uniform_batch;
    for (slot, input) in changed.iter_mut().enumerate() {
        if INSTANCE_MATRIX_MASK & (1u64 << slot) != 0 {
            *input = input.mul(Lane16::splat_f32(2.0));
        }
    }
    plan.bind_lanes(&changed);
    assert!(plan.cache_valid, "a changed uniform batch must cache again");
    assert!(
        plan.coefs
            .iter()
            .zip(&cached)
            .any(|(a, b)| { a.to_array().map(f32::to_bits) != b.to_array().map(f32::to_bits) }),
        "changed instance values did not rebind the coefficients"
    );
}

#[test]
fn uniform_nan_batch_does_not_use_the_scalar_cache() {
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let mut plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    assert!(
        !plan.inst_slots.is_empty(),
        "instance slots were not collected"
    );
    let slots = plan.inst_slots.clone();
    let mut batch = instanced_inputs(INSTANCE_MATRIX_MASK);
    for slot in slots {
        batch[usize::from(slot.slot)] = Lane16::splat_f32(f32::NAN);
    }
    plan.bind_lanes(&batch);
    assert!(
        !plan.cache_valid,
        "a uniform NaN batch must not enter the scalar cache"
    );
    let finite = instanced_inputs(INSTANCE_MATRIX_MASK);
    plan.bind_lanes(&finite);
    assert!(plan.cache_valid, "a finite uniform batch must cache again");
}

/// Splits two instanced batches across the low and high eight lanes.
fn split_batch(a: &[Lane16; 64], b: &[Lane16; 64], b_low: bool) -> [Lane16; 64] {
    let mut out = [Lane16::zero(); 64];
    for (slot, value) in out.iter_mut().enumerate() {
        let (low, high) = if b_low { (b, a) } else { (a, b) };
        *value = Lane16([
            low[slot].0[0],
            low[slot].0[1],
            high[slot].0[2],
            high[slot].0[3],
        ]);
    }
    out
}

fn scaled_instanced_inputs(instance_mask: u64, scale: f32, bias: f32) -> [Lane16; 64] {
    let mut lanes = instanced_inputs(instance_mask);
    for (slot, input) in lanes.iter_mut().enumerate() {
        if instance_mask & (1u64 << slot) != 0 {
            *input = input
                .mul(Lane16::splat_f32(scale))
                .add(Lane16::splat_f32(bias));
        }
    }
    lanes
}

fn assert_outputs_equal(a: &[Lane16], b: &[Lane16]) {
    for (slot, (left, right)) in a.iter().zip(b).enumerate() {
        assert_eq!(
            left.to_array().map(f32::to_bits),
            right.to_array().map(f32::to_bits),
            "slot {slot} differs"
        );
    }
}

#[test]
fn uniform_lane_reuse_matches_a_fresh_bind() {
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let a = instanced_inputs(INSTANCE_MATRIX_MASK);
    let b = scaled_instanced_inputs(INSTANCE_MATRIX_MASK, 2.0, 0.25);
    let mut fresh = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    fresh.bind_lanes(&b);
    assert_eq!(
        fresh.uniform_lane, 0,
        "a fresh uniform bind must splat lane 0"
    );
    let mut want = vec![Lane16::zero(); slots];
    fresh.exec_16(&b, &mut want);
    compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &b);

    let mut plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    for (b_low, expected_lane) in [(false, 8u8), (true, 0u8)] {
        let mixed = split_batch(&a, &b, b_low);
        plan.bind_lanes(&mixed);
        assert_eq!(plan.uniform_lane, u8::MAX, "a mixed batch must bind wide");
        plan.bind_lanes(&b);
        assert_eq!(
            plan.uniform_lane, expected_lane,
            "reused wide lane mismatch"
        );
        let mut got = vec![Lane16::zero(); slots];
        plan.exec_16(&b, &mut got);
        assert_outputs_equal(&got, &want);
        plan.bind_lanes(&b);
        assert_eq!(
            plan.uniform_lane, expected_lane,
            "a cache hit must keep the lane"
        );
    }
}

#[test]
fn bind_lanes_uniform_matches_the_wide_lane_bits() {
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let batch = scaled_instanced_inputs(INSTANCE_MATRIX_MASK, -1.5, 0.75);
    let mut plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    plan.bind_lanes_uniform(&batch);
    assert_eq!(plan.uniform_lane, 0);
    let mut got = vec![Lane16::zero(); slots];
    plan.exec_16(&batch, &mut got);
    let mut wide = plan.clone();
    wide.bind_lanes(&batch);
    let mut want = vec![Lane16::zero(); slots];
    wide.exec_16(&batch, &mut want);
    assert_outputs_equal(&got, &want);
    for coef in plan.bind_coefs.iter() {
        let bound = plan.coefs[coef.dst as usize].to_array();
        assert!(bound
            .iter()
            .all(|value| value.to_bits() == bound[0].to_bits()));
    }
}

const LONG_INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec2 a0;
        attribute vec2 a1;
        attribute vec2 a2;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            float x = a0.x + a1.x + a2.x + a0.y + a1.y + a2.y;
            v_uv = a0;
            gl_Position = u_vp * a_instance * vec4(x, a0.x, a0.y, 1.0);
        }
    "#;

#[test]
fn long_affine_rows_with_instances_broadcast_lane_bits() {
    let prog = program_with(
        LONG_INSTANCED_VS,
        FS,
        &[("a0", 0), ("a1", 1), ("a2", 2), ("a_instance", 3)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    const MASK: u64 = 0xffff << 12;
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let a = instanced_inputs(MASK);
    let b = scaled_instanced_inputs(MASK, 0.5, -0.125);
    let mut plan = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
        .expect("plan");
    assert!(
        !plan.affine_long_rows.is_empty(),
        "expected long affine rows"
    );
    plan.bind_lanes(&split_batch(&a, &b, false));
    plan.bind_lanes(&b);
    assert_eq!(
        plan.uniform_lane, 0,
        "long rows must broadcast to full splats"
    );
    let mut got = vec![Lane16::zero(); slots];
    plan.exec_16(&b, &mut got);
    let mut fresh = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
        .expect("plan");
    fresh.bind_lanes(&b);
    let mut want = vec![Lane16::zero(); slots];
    fresh.exec_16(&b, &mut want);
    assert_outputs_equal(&got, &want);
    compare_with_mask(&prog, &uniforms, MASK, &b);
}

const THREE_INSTANCING_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vViewPosition;
        in vec2 vMapUv;
        in vec4 vColor;
        in vec3 vNormal;
        out vec4 outColor;
        void main() {
            outColor = vec4(vViewPosition + vNormal, vMapUv.x) * vColor;
        }
    "#;

const THREE_INSTANCING_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 position;
        layout(location = 1) in vec3 normal;
        layout(location = 2) in vec2 uv;
        layout(location = 3) in mat4 instanceMatrix;
        layout(location = 7) in vec3 instanceColor;
        uniform mat4 projectionMatrix;
        uniform mat4 modelViewMatrix;
        uniform mat3 normalMatrix;
        uniform mat3 mapTransform;
        out vec3 vViewPosition;
        out vec2 vMapUv;
        out vec4 vColor;
        out vec3 vNormal;
        void main() {
            vMapUv = (mapTransform * vec3(uv, 1.0)).xy;
            vColor = vec4(1.0);
            vColor.rgb *= instanceColor.rgb;
            vec3 transformedNormal = normal;
            mat3 im = mat3(instanceMatrix);
            transformedNormal /= vec3(dot(im[0], im[0]), dot(im[1], im[1]), dot(im[2], im[2]));
            transformedNormal = im * transformedNormal;
            transformedNormal = normalMatrix * transformedNormal;
            vNormal = normalize(transformedNormal);
            vec4 mvPosition = vec4(position, 1.0);
            mvPosition = instanceMatrix * mvPosition;
            mvPosition = modelViewMatrix * mvPosition;
            gl_Position = projectionMatrix * mvPosition;
            vViewPosition = -mvPosition.xyz;
        }
    "#;

const THREE_INSTANCE_MASK: u64 = (0xffffu64 << 12) | (0x7u64 << 28);

fn three_instancing_program() -> crate::shader::CompiledProgram {
    compile_and_link(
        THREE_INSTANCING_VS,
        THREE_INSTANCING_FS,
        GlApi::WebGl2,
        &[
            ("position".to_string(), 0),
            ("normal".to_string(), 1),
            ("uv".to_string(), 2),
            ("instanceMatrix".to_string(), 3),
            ("instanceColor".to_string(), 7),
        ],
    )
    .expect("three instancing compile")
}

fn three_instance_lanes(matrix: &[f32; 16], color: [f32; 3]) -> [Lane16; 64] {
    let mut lanes = inputs();
    for (offset, value) in matrix.iter().enumerate() {
        lanes[12 + offset] = Lane16::splat_f32(*value);
    }
    for (offset, value) in color.iter().enumerate() {
        lanes[28 + offset] = Lane16::splat_f32(*value);
    }
    lanes
}

fn non_uniform_instance_matrices() -> [[f32; 16]; 3] {
    let (sin, cos) = 0.37f32.sin_cos();
    [
        [
            1.7, 0.2, -0.1, 0.0, -0.3, 0.6, 0.15, 0.0, 0.05, -0.2, 2.3, 0.0, 0.4, -0.7, 1.1, 1.0,
        ],
        [
            2.0 * cos,
            0.0,
            2.0 * sin,
            0.0,
            0.0,
            0.5,
            0.0,
            0.0,
            -1.5 * sin,
            0.0,
            1.5 * cos,
            0.0,
            0.75,
            -0.5,
            1.25,
            1.0,
        ],
        [
            -1.25, 0.35, 0.0, 0.0, 0.1, 0.75, -0.2, 0.0, 0.0, 0.15, 3.0, 0.0, -0.6, 0.3, -2.0, 1.0,
        ],
    ]
}

#[test]
fn three_instancing_normal_scaling_folds_and_matches_the_vm() {
    let prog = three_instancing_program();
    let kernel = VsFastKernel::detect(&prog.vs).expect("three instancing stage matches");
    let uniforms = uniform_array(
        &prog,
        &[
            ("projectionMatrix", &rotation()),
            ("modelViewMatrix", &rotation()),
            (
                "normalMatrix",
                &[2.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 1.5],
            ),
            (
                "mapTransform",
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 0.25, 1.0],
            ),
        ],
    );
    assert!(
        kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, 0)
            .is_none(),
        "an unmarked instance matrix must stay on the VM"
    );
    let plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            THREE_INSTANCE_MASK,
        )
        .expect("plan");
    assert!(
        plan.uses_instance_attributes(),
        "the instance matrix must bind per instance"
    );
    assert!(plan.bound_coefficient_count() > 0, "no bound coefficients");
    let matrices = non_uniform_instance_matrices();
    let colors = [[0.25, 0.75, 0.5], [0.9, 0.1, 0.35], [0.4, 0.4, 0.8]];
    for (matrix, color) in matrices.iter().zip(colors) {
        let lanes = three_instance_lanes(matrix, color);
        compare_with_mask(&prog, &uniforms, THREE_INSTANCE_MASK, &lanes);
    }
    // A batch holding two different instances in its lane halves must bind wide.
    let a = three_instance_lanes(&matrices[0], colors[0]);
    let b = three_instance_lanes(&matrices[1], colors[1]);
    let mixed = split_batch(&a, &b, false);
    compare_with_mask(&prog, &uniforms, THREE_INSTANCE_MASK, &mixed);
}

const SQRT_INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec3 v_normal;
        void main() {
            float sx = sqrt(dot(a_instance[0].xyz, a_instance[0].xyz));
            v_normal = a_pos / vec3(sx);
            gl_Position = u_vp * a_instance * vec4(a_pos, 1.0);
        }
    "#;

#[test]
fn per_instance_sqrt_and_divide_bind_and_match_the_vm() {
    let prog = program_with(
        SQRT_INSTANCED_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_instance", 1)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("per-instance sqrt stage matches");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    assert!(
        kernel
            .prepare_with_scratch(
                &mut VsFastScratch::default(),
                &uniforms,
                INSTANCE_MATRIX_MASK
            )
            .is_some(),
        "per-instance sqrt plan"
    );
    let mut lanes = instanced_inputs(INSTANCE_MATRIX_MASK);
    let matrix: [f32; 16] = [
        1.5, 0.25, -0.5, 0.0, 0.1, 0.75, 0.2, 0.0, -0.3, 0.4, 2.0, 0.0, 0.25, -0.5, 1.0, 1.0,
    ];
    for (offset, value) in matrix.iter().enumerate() {
        lanes[4 + offset] = Lane16::splat_f32(*value);
    }
    compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &lanes);
}

#[test]
fn animated_uniform_rebuild_reuses_plan_buffers() {
    let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let mut uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let mut scratch = VsFastScratch::default();
    let plan = kernel
        .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
        .expect("plan");
    let steps_ptr = plan.steps.as_ptr();
    let coefs_ptr = plan.coefs.as_ptr();
    let bind_ops_ptr = plan.bind_ops.as_ptr();
    let bind_values_ptr = plan.bind_values.as_ptr();
    scratch.recycle(Some(plan));
    uniforms[0] = uniforms[0] * 1.5 + 0.25;
    let rebuilt = kernel
        .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
        .expect("rebuilt plan");
    assert_eq!(
        rebuilt.steps.as_ptr(),
        steps_ptr,
        "steps buffer was reallocated"
    );
    assert_eq!(
        rebuilt.coefs.as_ptr(),
        coefs_ptr,
        "coefficient buffer was reallocated"
    );
    assert_eq!(
        rebuilt.bind_ops.as_ptr(),
        bind_ops_ptr,
        "bind tape was reallocated"
    );
    assert_eq!(
        rebuilt.bind_values.as_ptr(),
        bind_values_ptr,
        "bind values were reallocated"
    );
    compare_with_mask(
        &prog,
        &uniforms,
        INSTANCE_MATRIX_MASK,
        &instanced_inputs(INSTANCE_MATRIX_MASK),
    );
}

const TRIG_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_mvp;
        uniform vec4 u_params;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            vec3 p = a_pos;
            p.x += sin(u_params.x + a_pos.y * 4.0) * u_params.y;
            v_normal = a_normal;
            v_uv = a_uv;
            gl_Position = u_mvp * vec4(p, 1.0);
        }
    "#;

#[test]
fn trig_feature_matches_the_vm() {
    let prog = program_with(
        TRIG_VS,
        FS_CHAIN,
        &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("trig stage matches");
    let uniforms = uniform_array(
        &prog,
        &[("u_mvp", &rotation()), ("u_params", &[0.3, 0.7, 1.0, 1.0])],
    );
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert!(
        plan.pure_affine,
        "a trig feature plan must take the row evaluator"
    );
    assert_eq!(plan.feature_count(), 1, "expected one sin feature");
    compare(&prog, &uniforms, &full_inputs());
}

const POINTS_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec2 aGrid;
        uniform mat4 uMvp;
        uniform float uTime;
        out vec3 vColor;
        void main() {
            float x = aGrid.x;
            float y = aGrid.y;
            float wave = sin(x * 4.0 + uTime) * 0.12
                       + cos(y * 3.0 - uTime * 0.7) * 0.10
                       + sin((x + y) * 2.0) * 0.06;
            vec3 pos = vec3(x * 1.05, y * 0.8 + wave, wave * 0.8);
            gl_Position = uMvp * vec4(pos, 1.0);
            float sizeT = 0.5 + 0.5 * sin(x * 5.0 + y * 3.0 + uTime * 1.3);
            gl_PointSize = mix(3.0, 10.0, sizeT);
            vColor = mix(vec3(0.15, 0.45, 0.95), vec3(0.95, 0.55, 0.25), 0.5 + 0.5 * y);
        }
    "#;

const POINTS_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vColor;
        out vec4 fragColor;
        void main() { fragColor = vec4(vColor, 1.0); }
    "#;

#[test]
fn trig_and_mix_features_match_the_vm() {
    let prog = compile_and_link(
        POINTS_VS,
        POINTS_FS,
        GlApi::WebGl2,
        &[("aGrid".to_string(), 0)],
    )
    .expect("points compile");
    let kernel = VsFastKernel::detect(&prog.vs).expect("points stage matches");
    let uniforms = uniform_array(&prog, &[("uMvp", &rotation()), ("uTime", &[0.37])]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert_eq!(plan.feature_count(), 4, "expected four trig features");
    compare(&prog, &uniforms, &full_inputs());
}

const PARALLAX_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in vec2 aUv;
        uniform mat4 uViewProj;
        uniform mat4 uModel;
        out vec3 vWorld;
        out vec3 vTangent;
        out vec3 vBitangent;
        out vec3 vNormal;
        out vec2 vUv;
        void main() {
            vec4 world = uModel * vec4(aPos, 1.0);
            vWorld = world.xyz;
            vTangent = normalize((uModel * vec4(1.0, 0.0, 0.0, 0.0)).xyz);
            vBitangent = normalize((uModel * vec4(0.0, 1.0, 0.0, 0.0)).xyz);
            vNormal = normalize(cross(vTangent, vBitangent));
            vUv = aUv;
            gl_Position = uViewProj * world;
        }
    "#;

const PARALLAX_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vWorld;
        in vec3 vTangent;
        in vec3 vBitangent;
        in vec3 vNormal;
        in vec2 vUv;
        out vec4 fragColor;
        void main() {
            fragColor = vec4(vWorld + vTangent + vBitangent + vNormal, vUv.x);
        }
    "#;

#[test]
fn uniform_normalize_and_cross_fold_to_constants() {
    let prog = compile_and_link(
        PARALLAX_VS,
        PARALLAX_FS,
        GlApi::WebGl2,
        &[("aPos".to_string(), 0), ("aUv".to_string(), 1)],
    )
    .expect("parallax compile");
    let kernel = VsFastKernel::detect(&prog.vs).expect("parallax stage matches");
    let mut model = rotation();
    model[0] *= 2.0;
    model[1] *= 2.0;
    model[2] *= 2.0;
    let uniforms = uniform_array(&prog, &[("uViewProj", &rotation()), ("uModel", &model)]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert!(plan.pure_affine, "the folded normalize stage stays affine");
    assert_eq!(
        plan.feature_count(),
        0,
        "uniform normalize and cross must fold"
    );
    compare(&prog, &uniforms, &full_inputs());
}

const CLAMP_TRUNC_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in vec3 aColor;
        layout(location = 2) in float aDepth;
        layout(location = 3) in float aId;
        uniform float uDepthBias;
        flat out int vId;
        out vec3 vColor;
        out float vDepth;
        out vec2 vLocal;
        void main() {
            vColor = aColor;
            vDepth = clamp(aDepth + uDepthBias, 0.0, 1.0);
            vLocal = aPos.xy;
            vId = int(aId + 0.5);
            gl_Position = vec4(aPos.xy, 0.0, 1.0);
        }
    "#;

const CLAMP_TRUNC_FS: &str = r#"#version 300 es
        precision mediump float;
        flat in int vId;
        in vec3 vColor;
        in float vDepth;
        in vec2 vLocal;
        out vec4 fragColor;
        void main() {
            fragColor = vec4(vColor * vDepth, float(vId) + vLocal.x);
        }
    "#;

#[test]
fn clamp_and_trunc_features_match_the_vm() {
    let prog = compile_and_link(
        CLAMP_TRUNC_VS,
        CLAMP_TRUNC_FS,
        GlApi::WebGl2,
        &[
            ("aPos".to_string(), 0),
            ("aColor".to_string(), 1),
            ("aDepth".to_string(), 2),
            ("aId".to_string(), 3),
        ],
    )
    .expect("clamp/trunc compile");
    let kernel = VsFastKernel::detect(&prog.vs).expect("clamp/trunc stage matches");
    let uniforms = uniform_array(&prog, &[("uDepthBias", &[0.25])]);
    let plan = kernel.prepare(&uniforms).expect("plan");
    assert_eq!(plan.feature_count(), 2, "expected clamp and trunc features");
    compare(&prog, &uniforms, &full_inputs());
}

const INSTANCED_TRUNC_VS: &str = r#"#version 300 es
        precision highp float;
        precision highp int;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in mat4 instanceMatrix;
        layout(location = 5) in float aId;
        uniform mat4 uMvp;
        flat out int vId;
        void main() {
            vId = int(aId + 0.5);
            gl_Position = uMvp * instanceMatrix * vec4(aPos, 1.0);
        }
    "#;

const INSTANCED_TRUNC_FS: &str = r#"#version 300 es
        precision mediump float;
        flat in int vId;
        out vec4 fragColor;
        void main() { fragColor = vec4(float(vId), 0.0, 0.0, 1.0); }
    "#;

#[test]
fn instanced_trunc_feature_binds_per_instance() {
    let prog = compile_and_link(
        INSTANCED_TRUNC_VS,
        INSTANCED_TRUNC_FS,
        GlApi::WebGl2,
        &[
            ("aPos".to_string(), 0),
            ("instanceMatrix".to_string(), 1),
            ("aId".to_string(), 5),
        ],
    )
    .expect("instanced trunc compile");
    let kernel = VsFastKernel::detect(&prog.vs).expect("instanced trunc stage matches");
    let uniforms = uniform_array(&prog, &[("uMvp", &rotation())]);
    // `instanceMatrix` covers slots 4..20 and `aId` slot 20.
    const MASK: u64 = 0x1f_fff0;
    let plan = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
        .expect("plan");
    assert_eq!(plan.feature_count(), 1, "expected one trunc feature");
    compare_with_mask(&prog, &uniforms, MASK, &instanced_inputs(MASK));
    compare_with_mask(&prog, &uniforms, MASK, &full_inputs());
}

const INSTANCED_TRIG_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            vec3 p = a_pos;
            p.x += sin(a_instance[3].x);
            v_uv = a_pos.xy;
            gl_Position = u_vp * a_instance * vec4(p, 1.0);
        }
    "#;

#[test]
fn instanced_trig_feature_binds_per_instance() {
    let prog = program_with(INSTANCED_TRIG_VS, FS, &[("a_pos", 0), ("a_instance", 1)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("instanced trig matches");
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let plan = kernel
        .prepare_with_scratch(
            &mut VsFastScratch::default(),
            &uniforms,
            INSTANCE_MATRIX_MASK,
        )
        .expect("plan");
    assert_eq!(plan.feature_count(), 1, "expected one sin feature");
    compare_with_mask(
        &prog,
        &uniforms,
        INSTANCE_MATRIX_MASK,
        &instanced_inputs(INSTANCE_MATRIX_MASK),
    );
    compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &full_inputs());
}

#[test]
fn feature_limits_and_non_affine_inputs_fall_back() {
    // A feature inner expression must be affine, so `sin` of a bilinear product rejects.
    const BILINEAR_TRIG_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            attribute vec2 a_uv;
            attribute vec2 a_aux;
            void main() {
                gl_Position = vec4(sin(a_pos.x * a_uv.x * a_aux.x), a_pos.z, 0.0, 1.0);
            }
        "#;
    let prog = program_with(
        BILINEAR_TRIG_VS,
        FS_PLAIN,
        &[("a_pos", 0), ("a_uv", 1), ("a_aux", 2)],
    );
    assert!(
        VsFastKernel::detect(&prog.vs).is_none(),
        "bilinear sin must fall back"
    );

    // A stage with a feature plus a bilinear row cannot use the feature row evaluator.
    const MIXED_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            void main() {
                gl_Position = vec4(sin(a_pos.x), a_pos.y * a_pos.z, 0.0, 1.0);
            }
        "#;
    let prog = program_with(MIXED_VS, FS_PLAIN, &[("a_pos", 0)]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("symbolic stage matches");
    assert!(
        kernel.prepare(&uniform_array(&prog, &[])).is_none(),
        "feature plus bilinear must fall back at prepare"
    );

    // More distinct features than the plan holds must stay on the VM.
    let mut terms = String::from("0.0");
    for index in 1..=17 {
        terms.push_str(&format!(" + sin(a_pos.x * {index}.0 + a_pos.y * 0.25)"));
    }
    let source = format!(
        "precision highp float;\nattribute vec3 a_pos;\nvoid main() {{\n\
         gl_Position = vec4({terms}, a_pos.z, 0.0, 1.0);\n}}"
    );
    let prog = program_with(&source, FS_PLAIN, &[("a_pos", 0)]);
    assert!(
        VsFastKernel::detect(&prog.vs).is_none(),
        "feature cap must fall back"
    );
}

/// Uniform on the left of an instance matrix chain, which the plan distributes into affine
/// instance coefficients.
const INSTANCED_LEFT_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec3 v_normal;
        void main() {
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
            gl_Position = u_vp * a_instance * vec4(a_pos, 1.0);
        }
    "#;

#[test]
fn uniform_times_instance_matrix_stays_affine_and_matches_bits() {
    const MASK: u64 = 0xffff << 8;
    let left = program_with(
        INSTANCED_LEFT_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
    );
    let left_uniforms = uniform_array(&left, &[("u_vp", &rotation())]);
    let left_kernel = VsFastKernel::detect(&left.vs).expect("left kernel");
    let mut left_plan = left_kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &left_uniforms, MASK)
        .expect("left plan");
    assert!(!left_plan.bind_ops.is_empty(), "instance coefficients bind");
    assert!(
        left_plan
            .bind_ops
            .iter()
            .all(|op| matches!(op, BindOp::Affine { .. })),
        "a uniform constant times an instance coefficient must stay affine"
    );
    let slots = vert_out::VARYING_BASE as usize + left.total_varying_slots as usize;
    let a = instanced_inputs(MASK);
    let b = scaled_instanced_inputs(MASK, 0.5, -0.125);
    for batch in [&a, &split_batch(&a, &b, false), &split_batch(&a, &b, true)] {
        left_plan.bind_lanes(batch);
        let mut got = vec![Lane16::zero(); slots];
        let mut want = vec![Lane16::zero(); slots];
        left_plan.exec_16(batch, &mut got);
        left_plan.exec_16_general(batch, &mut want);
        assert_outputs_equal(&got, &want);
    }
    compare_with_mask(&left, &left_uniforms, MASK, &a);
    // Negative control: the uniform on the right side of the chain folds the same way.
    const RIGHT_UNIFORM_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec3 v_normal;
        void main() {
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
            gl_Position = a_instance * u_vp * vec4(a_pos, 1.0);
        }
    "#;
    let flipped = program_with(
        RIGHT_UNIFORM_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
    );
    let flipped_uniforms = uniform_array(&flipped, &[("u_vp", &rotation())]);
    let flipped_kernel = VsFastKernel::detect(&flipped.vs).expect("flipped kernel");
    let flipped_plan = flipped_kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &flipped_uniforms, MASK)
        .expect("flipped plan");
    assert!(
        flipped_plan
            .bind_ops
            .iter()
            .all(|op| matches!(op, BindOp::Affine { .. })),
        "a uniform on the right must also distribute into affine coefficients"
    );
    compare_with_mask(&flipped, &flipped_uniforms, MASK, &a);
}

#[test]
fn two_instance_attributes_keep_their_nonlinear_bind_ops() {
    // Negative control: multiplying two instance-dependent attributes has no affine form, so
    // the bind tape must keep a nonlinear op rather than distributing either operand.
    const VS: &str = r#"
        precision highp float;
        attribute vec2 a_pos;
        attribute vec2 a_offset;
        attribute vec2 a_scale;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            v_uv = a_pos;
            gl_Position = u_vp * vec4(a_pos + a_offset * a_scale, 0.0, 1.0);
        }
    "#;
    const MASK: u64 = (0x3 << 4) | (0x3 << 8);
    let prog = program_with(VS, FS, &[("a_pos", 0), ("a_offset", 1), ("a_scale", 2)]);
    let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let plan = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
        .expect("plan");
    assert!(
        plan.bind_ops
            .iter()
            .any(|op| !matches!(op, BindOp::Affine { .. })),
        "two instance attributes must keep a nonlinear bind op"
    );
    compare_with_mask(&prog, &uniforms, MASK, &instanced_inputs(MASK));
}

/// Throughput of the plan against the VM on one batch, for the release benchmark.
#[test]
#[ignore = "timing harness: run with --release --ignored --nocapture"]
fn batch_throughput() {
    use std::time::Instant;

    let prog = program_with(
        CHAIN_VS,
        FS_CHAIN,
        &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(
        &prog,
        &[
            ("u_proj", &rotation()),
            ("u_view", &rotation()),
            ("u_model", &rotation()),
            (
                "u_normal_mat",
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            ),
        ],
    );
    let plan = kernel.prepare(&uniforms).expect("plan");
    let inputs = inputs();
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut outputs = vec![Lane16::zero(); slots];
    let mut vm = ShaderVm::new();
    vm.init_draw(&prog.vs, &uniforms, &NullSampler);
    let builtins = VertexBuiltins {
        vertex_id: Lane16::zero(),
        instance_id: Lane16::zero(),
    };
    const BATCHES: usize = 20_000;
    for _ in 0..1_000 {
        plan.exec_16(&inputs, &mut outputs);
    }
    let start = Instant::now();
    for _ in 0..BATCHES {
        plan.exec_16(&inputs, &mut outputs);
    }
    let plan_ns = start.elapsed().as_nanos() as f64 / BATCHES as f64;
    let start = Instant::now();
    for _ in 0..BATCHES {
        vm.exec_vertex(
            &prog.vs,
            &uniforms,
            &NullSampler,
            &builtins,
            &inputs,
            &mut outputs,
        );
    }
    let vm_ns = start.elapsed().as_nanos() as f64 / BATCHES as f64;
    println!(
        "vs kernel: {plan_ns:.0} ns/batch ({} steps) vs vm {vm_ns:.0} ns/batch ({} ops) \
         = {:.2}x, {:.2} vs {:.2} ns/vertex",
        plan.step_count(),
        kernel.op_count(),
        vm_ns / plan_ns,
        plan_ns / 16.0,
        vm_ns / 16.0
    );
}

/// Throughput of the instanced plan against the VM on one batch, for the release benchmark.
/// The batch holds one instance's `three_inst` vertices, so `bind_lanes` runs once per batch.
#[test]
#[ignore = "timing harness: run with --release --ignored --nocapture"]
fn instanced_batch_throughput() {
    use std::time::Instant;

    const MASK: u64 = 0xffff << 8;
    let prog = program_with(
        INSTANCED_MVP_VS,
        FS_NORMAL,
        &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
    );
    let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
    let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
    let mut plan = kernel
        .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
        .expect("plan");
    let inputs = instanced_inputs(MASK);
    let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let mut outputs = vec![Lane16::zero(); slots];
    let mut vm = ShaderVm::new();
    vm.init_draw(&prog.vs, &uniforms, &NullSampler);
    let builtins = VertexBuiltins {
        vertex_id: Lane16::zero(),
        instance_id: Lane16::zero(),
    };
    const BATCHES: usize = 2_000;
    let mut plan_ns = f64::INFINITY;
    let mut vm_ns = f64::INFINITY;
    for _ in 0..24 {
        let start = Instant::now();
        for _ in 0..BATCHES {
            plan.bind_lanes(&inputs);
            plan.exec_16(&inputs, &mut outputs);
        }
        plan_ns = plan_ns.min(start.elapsed().as_nanos() as f64 / BATCHES as f64);
        let start = Instant::now();
        for _ in 0..BATCHES {
            vm.exec_vertex(
                &prog.vs,
                &uniforms,
                &NullSampler,
                &builtins,
                &inputs,
                &mut outputs,
            );
        }
        vm_ns = vm_ns.min(start.elapsed().as_nanos() as f64 / BATCHES as f64);
    }
    println!(
        "instanced vs kernel: {plan_ns:.0} ns/batch ({} steps, {} bound coefficients) vs vm \
         {vm_ns:.0} ns/batch ({} ops) = {:.2}x, {:.2} vs {:.2} ns/vertex",
        plan.step_count(),
        plan.bound_coefficient_count(),
        kernel.op_count(),
        vm_ns / plan_ns,
        plan_ns / 16.0,
        vm_ns / 16.0
    );
}
