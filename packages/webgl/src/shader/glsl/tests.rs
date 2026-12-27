// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;

use super::*;
use crate::math::{Lane16, Lane4};
use crate::shader::preprocess::preprocess_with_extensions;
use crate::shader::ir::{
    frag_out, needs_quad_neighbours, BitOp, BitUnOp, CompiledShader, IntBinOp, NullSampler, Op,
    TextureSampler, MAX_MRT_OUTPUTS,
};
use crate::shader::codegen::MAX_RAW_OPS;
use crate::shader::opt::optimize_and_verify;
use crate::shader::vm::{FragmentBuiltins, ShaderVm};

fn compile(src: &str, stage: ShaderStage, api: GlApi) -> Result<RawShader, String> {
    compile_stage_with_extensions(src, stage, api, ShaderExtensions::all())
}

fn ok(src: &str, stage: ShaderStage, api: GlApi) -> RawShader {
    match compile(src, stage, api) {
        Ok(s) => s,
        Err(e) => panic!("{e}\n{src}"),
    }
}

fn err(src: &str, stage: ShaderStage, api: GlApi) -> String {
    match compile(src, stage, api) {
        Ok(_) => panic!("expected an error:\n{src}"),
        Err(e) => e,
    }
}

const BLINN_VS: &str = r#"
precision highp float;
attribute vec3 a_position;
attribute vec3 a_normal;
attribute vec2 a_uv;
uniform mat4 u_model;
uniform mat4 u_viewProj;
uniform mat3 u_normalMatrix;
varying vec3 v_worldPos;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  vec4 world = u_model * vec4(a_position, 1.0);
  v_worldPos = world.xyz;
  v_normal = normalize(u_normalMatrix * a_normal);
  v_uv = a_uv;
  gl_Position = u_viewProj * world;
}
"#;

const BLINN_FS: &str = r#"
precision highp float;
varying vec3 v_worldPos;
varying vec3 v_normal;
varying vec2 v_uv;
uniform sampler2D u_albedo;
uniform vec3 u_eye;
uniform vec3 u_lightPos[3];
uniform vec3 u_lightColor[3];
void main() {
  vec3 n = normalize(v_normal);
  vec3 albedo = texture2D(u_albedo, v_uv).rgb;
  vec3 color = albedo * 0.05;
  for (int i = 0; i < 3; i++) {
    vec3 L = u_lightPos[i] - v_worldPos;
    float d = length(L);
    vec3 l = L / d;
    float diff = max(dot(n, l), 0.0);
    vec3 V = normalize(u_eye - v_worldPos);
    vec3 H = normalize(l + V);
    float spec = pow(max(dot(n, H), 0.0), 64.0);
    color += (albedo * diff + vec3(spec)) * u_lightColor[i] / (1.0 + 0.1 * d * d);
  }
  gl_FragColor = vec4(color, 1.0);
}
"#;

#[test]
fn blinn_phong_compiles_with_reflection() {
    let vs = ok(BLINN_VS, ShaderStage::Vertex, GlApi::WebGl1);
    assert_eq!(vs.stage, ShaderStage::Vertex);
    assert_eq!(vs.reflection.attributes.len(), 3);
    assert_eq!(vs.reflection.attributes[0].name, "a_position");
    assert_eq!(vs.reflection.attributes[0].ty, GlType::Vec3);
    assert_eq!(vs.reflection.varyings.len(), 3);
    assert_eq!(vs.reflection.varyings[0].slot_start, 0);
    assert_eq!(vs.reflection.varyings[1].slot_start, 3);
    assert_eq!(vs.reflection.uniform_f32_count, 16 + 16 + 9);
    assert!(vs
        .ops
        .iter()
        .any(|op| matches!(op, Op::StoreOutput { slot: 0, .. })));

    let fs = ok(BLINN_FS, ShaderStage::Fragment, GlApi::WebGl1);
    assert_eq!(fs.reflection.sampler_count, 1);
    assert_eq!(fs.reflection.color_output_count, 1);
    assert!(!fs.reflection.uses_discard);
    let light = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_lightPos")
        .expect("u_lightPos");
    assert_eq!(light.array_len, 3);
    assert_eq!(light.ty, GlType::Vec3);
    let albedo = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_albedo")
        .expect("u_albedo");
    assert_eq!(albedo.sampler_slot, Some(0));
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::Sample2D { sampler: 0, .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));
}

const MAPLIBRE_VS: &str = r#"
precision mediump float;
uniform mat4 u_matrix;uniform bool u_flat;uniform float u_size[4];
attribute vec2 a_pos;attribute float a_size;
varying vec2 v_pos;
void main(){v_pos=a_pos;gl_Position=u_matrix*vec4(a_pos,0.0,1.0);}
"#;

const MAPLIBRE_FS: &str = r#"
precision mediump float;
uniform sampler2D u_image;uniform float u_opacity;uniform bool u_flat;
varying vec2 v_pos;
float unpack_float(vec4 v){return dot(v,vec4(1.0,1.0/255.0,1.0/65025.0,1.0/16581375.0));}
void main(){vec2 uv=v_pos;vec4 c=texture2D(u_image,uv);if(u_flat){gl_FragColor=vec4(c.rgb*u_opacity,1.0);return;}float d=unpack_float(c);vec2 p=gl_FragCoord.xy;gl_FragColor=vec4(vec3(d)*u_opacity,p.x*0.0);}
"#;

#[test]
fn maplibre_minified_compiles() {
    let vs = ok(MAPLIBRE_VS, ShaderStage::Vertex, GlApi::WebGl1);
    assert_eq!(vs.reflection.attributes.len(), 2);
    assert_eq!(vs.reflection.varyings.len(), 1);
    let weights = vs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_size")
        .expect("u_size");
    assert_eq!(weights.array_len, 4);

    let fs = ok(MAPLIBRE_FS, ShaderStage::Fragment, GlApi::WebGl1);
    assert_eq!(
        fs.reflection
            .uniforms
            .iter()
            .filter(|u| u.sampler_slot.is_some())
            .count(),
        1
    );
    // The helper's early `return` and `main`'s early `return` both lower to control flow.
    assert!(fs.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));
}

const THREE_VS: &str = r#"
precision highp float;
attribute vec3 a_position;
attribute vec3 a_normal;
uniform mat4 u_modelView;
varying vec3 v_normal;
varying vec3 v_view;
void main(){vec4 mv=u_modelView*vec4(a_position,1.0);v_view=mv.xyz;v_normal=a_normal;gl_Position=mv;}
"#;

const THREE_FS: &str = r#"
#define PI 3.141592653589793
precision highp float;
struct Light{vec3 pos;vec3 color;};
uniform Light u_light;
uniform samplerCube u_envMap;
varying vec3 v_normal;
varying vec3 v_view;
void main(){vec3 n=normalize(v_normal);vec3 L=normalize(u_light.pos-v_view);float d=max(dot(n,L),0.0);if(d<0.001)discard;vec3 env=textureCube(u_envMap,reflect(-v_view,n)).rgb;gl_FragColor=vec4(u_light.color*d+env*PI*0.01,1.0);}
"#;

#[test]
fn threejs_struct_and_cube_compile() {
    ok(THREE_VS, ShaderStage::Vertex, GlApi::WebGl1);
    let fs = ok(THREE_FS, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(fs.reflection.uses_discard);
    let pos = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_light.pos")
        .expect("u_light.pos");
    assert_eq!(pos.ty, GlType::Vec3);
    let color = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_light.color")
        .expect("u_light.color");
    assert_eq!(color.ty, GlType::Vec3);
    assert!(fs
        .reflection
        .uniforms
        .iter()
        .any(|u| u.name == "u_envMap" && u.ty == GlType::SamplerCube));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::SampleCube { .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::Discard)));
}

const ES3_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
uniform Scene { mat4 mvp; vec4 fog; };
flat out int v_id;
out vec3 v_normal;
void main(){v_id=gl_VertexID+gl_InstanceID;v_normal=a_normal;gl_Position=mvp*vec4(a_position,1.0);}
"#;

const ES3_FS: &str = r#"#version 300 es
precision highp float;
precision highp sampler2D;
flat in int v_id;
in vec3 v_normal;
uniform sampler2D u_tex;
out vec4 fragColor;
void main(){vec4 c=texelFetch(u_tex,ivec2(gl_FragCoord.xy),0);vec3 n=normalize(v_normal);float edge=dFdx(n.x)+dFdy(n.y);fragColor=vec4(c.rgb*edge+vec3(float(v_id)*0.0),1.0);}
"#;

#[test]
fn essl300_features_compile() {
    let vs = ok(ES3_VS, ShaderStage::Vertex, GlApi::WebGl2);
    assert_eq!(vs.reflection.attributes[0].location, Some(0));
    assert_eq!(vs.reflection.attributes[1].location, Some(1));
    assert_eq!(vs.reflection.attributes[0].slot_start, 0);
    assert_eq!(vs.reflection.attributes[1].slot_start, 4);
    assert!(vs
        .reflection
        .varyings
        .iter()
        .any(|v| v.name == "v_id" && v.flat));
    let mvp = vs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "mvp")
        .expect("unnamed block member mvp");
    assert_eq!(mvp.ty, GlType::Mat4);
    assert_eq!(mvp.block_name.as_deref(), Some("Scene"));
    assert!(vs
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoadBuiltin { id, .. } if *id == builtin_id::VERTEX_ID)));

    let fs = ok(ES3_FS, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 1);
    assert!(fs
        .reflection
        .varyings
        .iter()
        .any(|v| v.name == "v_id" && v.flat));
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::TexelFetch2D { .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::DfDx { .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::DfDy { .. })));
}

#[test]
fn negative_cases_return_errors() {
    let recursion = err(
            "precision highp float;\nfloat f(float x){return f(x);}\nvoid main(){gl_FragColor=vec4(f(1.0));}",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
    assert!(recursion.contains("recursion"), "{recursion}");

    let version = err(ES3_FS, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(version.contains("WebGL 1"), "{version}");

    let syntax = err(
        "precision highp float;\nvoid main( { gl_FragColor = vec4(1.0); }",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    assert!(syntax.starts_with("line "), "{syntax}");

    let vertex_discard = err("void main(){discard;}", ShaderStage::Vertex, GlApi::WebGl1);
    assert!(vertex_discard.contains("discard"), "{vertex_discard}");
}

#[test]
fn overload_calling_another_overload_inlines() {
    let src = r#"
precision highp float;
float sampleLum(vec2 uv) { return uv.x + uv.y; }
float sampleLum(vec2 uv, float bias) { return sampleLum(uv) + bias; }
void main() { gl_FragColor = vec4(sampleLum(vec2(0.25, 0.5), 0.125)); }
"#;
    let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &[], &NullSampler);
    assert!(alive.all_true());
    assert_eq!(outputs[0][0].to_array()[0], 0.875);
}

#[test]
fn direct_recursion_still_rejected() {
    let src = concat!(
        "precision highp float;\n",
        "float f(float x){return f(x);}\n",
        "void main(){gl_FragColor=vec4(f(1.0));}"
    );
    let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("recursion is not allowed"), "{e}");
}

#[test]
fn mutual_recursion_across_overloads_still_rejected() {
    let src = concat!(
        "precision highp float;\n",
        "float f(float x){return f(x, 1.0);}\n",
        "float f(float x, float y){return f(x);}\n",
        "void main(){gl_FragColor=vec4(f(1.0));}"
    );
    let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("recursion is not allowed"), "{e}");
}

#[test]
fn gl_frag_data_writes_multiple_attachments() {
    let src = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\nvoid main(){gl_FragData[1]=vec4(1.0);gl_FragData[0]=vec4(0.5);}\n";
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl1);
    assert_eq!(fs.reflection.color_output_count, 2);
    let slots: Vec<u16> = fs
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::StoreOutput { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect();
    assert!(slots.contains(&0) && slots.contains(&4), "{slots:?}");
}

#[test]
fn struct_array_and_block_uniforms_flatten() {
    let src = r#"#version 300 es
precision highp float;
struct Light { vec3 pos; vec3 color; };
uniform Light u_lights[2];
uniform Scene { mat4 viewProj; } scene;
out vec4 fragColor;
void main() {
  vec3 c = u_lights[0].pos + u_lights[1].color + scene.viewProj[3].xyz;
  fragColor = vec4(c, 1.0);
}
"#;
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let names: Vec<&str> = fs
        .reflection
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    for want in [
        "u_lights[0].pos",
        "u_lights[0].color",
        "u_lights[1].pos",
        "u_lights[1].color",
        "Scene.viewProj",
    ] {
        assert!(names.contains(&want), "missing {want}: {names:?}");
    }
    let block = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "Scene.viewProj")
        .expect("block");
    assert_eq!(block.block_name.as_deref(), Some("Scene"));
    assert_eq!(fs.reflection.uniform_f32_count, 12 + 16);
}

#[test]
fn arrays_construct_index_and_length() {
    let src = r#"#version 300 es
precision highp float;
uniform float u_weights[4];
out vec4 fragColor;
void main() {
  float k[3] = float[3](0.25, 0.5, 0.25);
  int i = 1;
  float acc = k[0] * u_weights[0] + k[i] * u_weights[1];
  float n = float(k.length());
  fragColor = vec4(acc, n, k[2], 1.0);
}
"#;
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let w = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_weights")
        .expect("u_weights");
    assert_eq!(w.array_len, 4);
    assert!(fs.ops.iter().any(|op| matches!(op, Op::Select { .. })));
}

/// More varying declarations than `MAX_VARYING_SLOTS` still filter by static use.
#[test]
fn fragment_varyings_past_the_slot_limit_filter_by_use() {
    let mut src = String::from("precision highp float;\n");
    for i in 0..70 {
        src.push_str(&format!("varying float v{i};\n"));
    }
    src.push_str("void main(){ gl_FragColor = vec4(v69, 0.0, 0.0, 1.0); }\n");
    let fs = ok(&src, ShaderStage::Fragment, GlApi::WebGl1);
    assert_eq!(fs.reflection.varyings.len(), 1);
    assert_eq!(fs.reflection.varyings[0].name, "v69");
}

#[test]
fn invariant_statements_are_accepted() {
    let src = r#"
precision highp float;
varying vec2 v_pos;
invariant v_pos;
invariant gl_Position;
void main(){v_pos=vec2(0.0);gl_Position=vec4(1.0);}
"#;
    let vs = ok(src, ShaderStage::Vertex, GlApi::WebGl1);
    assert_eq!(vs.reflection.varyings.len(), 1);
}

#[test]
fn repeated_swizzle_is_only_rejected_as_an_assignment_target() {
    let src = r#"
precision highp float;
void main() {
  vec4 comp = vec4(1.0);
  comp -= comp.xxyz * vec4(0.25);
  gl_FragColor = comp;
}
"#;
    ok(src, ShaderStage::Fragment, GlApi::WebGl1);

    let bad = r#"
precision highp float;
void main() {
  vec4 comp = vec4(1.0);
  comp.xxyz = vec4(0.0);
  gl_FragColor = comp;
}
"#;
    let e = err(bad, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("repeats a component"), "{e}");
}

fn fragment_builtins() -> FragmentBuiltins {
    FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::splat_f32(1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    }
}

/// Compiles, optimizes and executes a fragment shader over all 16 lanes.
fn run_fragment(
    src: &str,
    api: GlApi,
    inputs: &[Lane16],
    samplers: &dyn TextureSampler,
) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
    let raw = ok(src, ShaderStage::Fragment, api);
    let shader: CompiledShader = optimize_and_verify(raw).expect("optimizer accepts the shader");
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], samplers);
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let alive = vm.exec_fragment(
        &shader,
        &[],
        samplers,
        &fragment_builtins(),
        inputs,
        Lane16::all_ones(),
        &mut outputs,
    );
    (outputs, alive)
}

const SAMPLE_COLOR: [f32; 4] = [0.25, 0.5, 0.75, 1.0];

/// Records the sampler slots and explicit LODs the VM asks for.
struct RecordingSampler {
    size: (f32, f32),
    slots: RefCell<Vec<u8>>,
    lods: RefCell<Vec<[f32; 4]>>,
    us: RefCell<Vec<[f32; 4]>>,
    fetches: RefCell<Vec<[i32; 4]>>,
}

impl RecordingSampler {
    fn new(size: (f32, f32)) -> Self {
        Self {
            size,
            slots: RefCell::new(Vec::new()),
            lods: RefCell::new(Vec::new()),
            us: RefCell::new(Vec::new()),
            fetches: RefCell::new(Vec::new()),
        }
    }

    fn color() -> [Lane4; 4] {
        SAMPLE_COLOR.map(Lane4::splat_f32)
    }
}

impl TextureSampler for RecordingSampler {
    fn sample_2d(&self, sampler: u8, u: Lane4, _v: Lane4) -> [Lane4; 4] {
        self.slots.borrow_mut().push(sampler);
        self.us.borrow_mut().push(u.to_f32s());
        Self::color()
    }

    fn sample_2d_lod(&self, _sampler: u8, _u: Lane4, _v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.lods.borrow_mut().push(lod.to_f32s());
        Self::color()
    }

    fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
        Self::color()
    }

    fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
        self.fetches.borrow_mut().push(x.to_i32s());
        Self::color()
    }

    fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
        self.size
    }
}

#[test]
fn sampler_function_param_inlines_and_samples_correctly() {
    let src = r#"
precision highp float;
uniform sampler2D u_unused;
uniform sampler2D u_tex;
varying vec2 v_uv;
vec4 helper(sampler2D s, vec2 uv) { return texture2D(s, uv); }
vec4 outer(sampler2D t, vec2 uv) { return helper(t, uv); }
void main() { gl_FragColor = outer(u_tex, v_uv); }
"#;
    let samplers = RecordingSampler::new((1.0, 1.0));
    let inputs = vec![Lane16::splat_f32(0.5), Lane16::splat_f32(0.5)];
    let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &inputs, &samplers);
    assert!(alive.all_true());
    assert_eq!(
        *samplers.slots.borrow(),
        vec![1u8; 4],
        "u_tex is sampler slot 1"
    );
    for (c, want) in SAMPLE_COLOR.iter().enumerate() {
        for lane in outputs[0][c].to_array() {
            assert!((lane - want).abs() < 1e-6, "channel {c}: {lane} != {want}");
        }
    }
}

#[test]
fn sampler_local_var_still_rejected() {
    let src = "precision highp float;\nvoid main(){sampler2D local_s;gl_FragColor=vec4(1.0);}";
    let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("can only be a uniform"), "{e}");
}

#[test]
fn texture_bias_and_texture_grad_compute_lod() {
    let bias_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = texture(u_tex, v_uv, 2.0); }
"#;
    let uv = Lane16::from_array(core::array::from_fn(|i| i as f32 * 0.125));
    let inputs = [uv, Lane16::zero()];
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(bias_src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    let lods = samplers.lods.borrow();
    assert_eq!(lods.len(), 4);
    for quad in lods.iter() {
        for lod in quad {
            assert!((lod - 3.0).abs() < 1e-4, "bias lod {lod}");
        }
    }
    drop(lods);

    let grad_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = textureGrad(u_tex, v_uv, vec2(0.25, 0.0), vec2(0.0, 0.25)); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(grad_src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    let lods = samplers.lods.borrow();
    assert_eq!(lods.len(), 4);
    for quad in lods.iter() {
        for lod in quad {
            assert!((lod - 1.0).abs() < 1e-4, "grad lod {lod}");
        }
    }
    drop(lods);

    // The ES 1.00 spellings lower through the same bias / gradient paths.
    let es1_bias = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv, 2.0); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(es1_bias, GlApi::WebGl1, &inputs, &samplers);
    assert!(alive.all_true());
    assert_eq!(samplers.lods.borrow().len(), 4);

    let es1_grad = r#"#extension GL_EXT_shader_texture_lod : enable
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2DGradEXT(u_tex, v_uv, vec2(0.25, 0.0), vec2(0.0, 0.25)); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(es1_grad, GlApi::WebGl1, &inputs, &samplers);
    assert!(alive.all_true());
    assert_eq!(samplers.lods.borrow().len(), 4);

    ok(
            "precision highp float;\nuniform samplerCube u_c;\nvarying vec3 v_d;\nvoid main(){gl_FragColor=textureCube(u_c,v_d,1.0);}",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
}

#[test]
fn switch_case_fallthrough_default_and_nested_loop_break() {
    let src = r#"#version 300 es
precision highp float;
in float v_sel;
out vec4 fragColor;
void main() {
  int sel = int(v_sel);
  float result = -1.0;
  for (int outer = 0; outer < 2; outer++) {
    switch (sel) {
      case 0:
        result = 10.0;
        break;
        result = -5.0;
      case 1:
      case 2:
        result = 20.0;
        break;
      case 3:
        result = 0.0;
        for (int i = 0; i < 10; i++) {
          if (i == 3) break;
          result += 1.0;
        }
        break;
      default:
        result = 99.0;
    }
    result += float(outer);
  }
  fragColor = vec4(result, 0.0, 0.0, 1.0);
}
"#;
    let values: [f32; 16] = core::array::from_fn(|i| match i % 5 {
        0 => 0.0,
        1 => 1.0,
        2 => 2.0,
        3 => 3.0,
        _ => 99.0,
    });
    let (outputs, alive) = run_fragment(
        src,
        GlApi::WebGl2,
        &[Lane16::from_array(values)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let got = outputs[0][0].to_array();
    let want = values.map(|v| match v as i32 {
        0 => 11.0,
        1 | 2 => 21.0,
        3 => 4.0,
        _ => 100.0,
    });
    for lane in 0..16 {
        assert!(
            (got[lane] - want[lane]).abs() < 1e-6,
            "lane {lane}: {} != {}",
            got[lane],
            want[lane]
        );
        assert!((outputs[0][3].to_array()[lane] - 1.0).abs() < 1e-6);
    }
}

#[test]
fn struct_inline_variable_and_noperspective_compile() {
    let src = r#"#version 300 es
precision highp float;
struct Light { vec3 pos; vec3 color; } light;
out vec4 fragColor;
void main(){ fragColor = vec4(light.pos + light.color, 1.0); }
"#;
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));

    // noperspective requires the NV_shader_noperspective_interpolation extension,
    // which this context does not expose, so it is rejected.
    let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
noperspective out vec2 v_uv;
void main(){ v_uv = a_pos; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    let e = err(vs, ShaderStage::Vertex, GlApi::WebGl2);
    assert!(
        e.contains("noperspective") && e.contains("GL_NV_shader_noperspective_interpolation"),
        "{e}"
    );
}

#[test]
fn std140_block_layout_pads_vec3_float_and_arrays() {
    let src = r#"#version 300 es
precision highp float;
uniform Block { vec3 v; float f; float arr[2]; mat3 m; } blk;
out vec4 fragColor;
void main(){ fragColor = vec4(blk.v + vec3(blk.f + blk.arr[1]) + blk.m[0], 1.0); }
"#;
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let offset = |name: &str| {
        fs.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .map(|u| u.offset)
            .unwrap_or(u16::MAX)
    };
    assert_eq!(offset("Block.v"), 0);
    assert_eq!(offset("Block.f"), 3);
    assert_eq!(offset("Block.arr"), 4);
    assert_eq!(offset("Block.m"), 12);
    assert_eq!(fs.reflection.uniform_f32_count, 24);
}

#[test]
fn fragment_output_locations_follow_layout_qualifiers() {
    let single = r#"#version 300 es
precision highp float;
layout(location = 2) out vec4 c;
void main(){ c = vec4(1.0); }
"#;
    let fs = ok(single, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 3);
    assert!(
        fs.ops
            .iter()
            .any(|op| matches!(op, Op::StoreOutput { slot: 8, .. })),
        "{:?}",
        fs.ops
    );

    let spread = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 2) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
    let fs = ok(spread, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 3);
    let slots: Vec<u16> = fs
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::StoreOutput { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect();
    assert!(slots.contains(&0) && slots.contains(&8), "{slots:?}");

    let dup = r#"#version 300 es
precision highp float;
layout(location = 1) out vec4 a;
layout(location = 1) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
    let e = err(dup, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("share location"), "{e}");

    // GLES 3.0 §4.3.8.2: multiple outputs each need an explicit location.
    let gap = r#"#version 300 es
precision highp float;
layout(location = 1) out vec4 a;
out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
    let e = err(gap, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("explicit layout(location"), "{e}");
}

/// MapLibre's prelude and body both declare `fragColor`; the second is the same variable.
#[test]
fn redeclared_fragment_output_reuses_its_location() {
    let maplibre = r#"#version 300 es
precision highp float;
out vec4 fragColor;
out highp vec4 fragColor;
void main(){ fragColor = vec4(1.0, 0.25, 0.5, 1.0); }
"#;
    let fs = ok(maplibre, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 1);
    assert!(
        fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })),
        "{:?}",
        fs.ops
    );
    assert!(
        !fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { .. })),
        "{:?}",
        fs.ops
    );
    let (outputs, alive) = run_fragment(maplibre, GlApi::WebGl2, &[], &NullSampler);
    assert!(alive.all_true());
    for (channel, want) in [1.0, 0.25, 0.5, 1.0].into_iter().enumerate() {
        assert_eq!(
            outputs[0][channel].to_array()[0],
            want,
            "location 0 channel {channel}"
        );
    }
}

#[test]
fn distinct_fragment_outputs_keep_their_own_locations() {
    let distinct = r#"#version 300 es
precision highp float;
out vec4 a;
out vec4 b;
void main(){ a = vec4(1.0); b = vec4(0.5); }
"#;
    let e = err(distinct, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("explicit layout(location"), "{e}");

    let explicit = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 1) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(0.5); }
"#;
    let fs = ok(explicit, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 2);

    // The same name at the same explicit location is still one variable.
    let same = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 0) out vec4 a;
void main(){ a = vec4(1.0); }
"#;
    let fs = ok(same, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.color_output_count, 1);

    // A redeclaration that moves the name to another location is rejected.
    let conflict = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 1) out vec4 a;
void main(){ a = vec4(1.0); }
"#;
    let e = err(conflict, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("redeclared at location 1"), "{e}");
}

#[test]
fn parse_and_array_caps_fail_cleanly() {
    let deep = format!(
        "precision highp float;\nvoid main(){{ gl_FragColor = vec4({}1.0{}); }}",
        "(".repeat(200),
        ")".repeat(200)
    );
    let e = err(&deep, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("nest"), "{e}");

    let big = "precision highp float;\nvoid main(){ float a[5000]; gl_FragColor = vec4(a[0]); }";
    let e = err(big, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("array size"), "{e}");
}

#[test]
fn es3_inverse_hyperbolic_and_modf_execute() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(asinh(1.0), acosh(2.0), atanh(0.5), 1.0); }
"#;
    let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
    assert!(alive.all_true());
    let got: Vec<f32> = (0..3).map(|c| outputs[0][c].to_array()[0]).collect();
    assert!((got[0] - 0.8813736).abs() < 1e-4, "{got:?}");
    assert!((got[1] - 1.316_958).abs() < 1e-4, "{got:?}");
    assert!((got[2] - 0.54930615).abs() < 1e-4, "{got:?}");

    let modf = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float ip; float frac = modf(-2.75, ip); fragColor = vec4(ip, frac, 0.0, 1.0); }
"#;
    let (outputs, alive) = run_fragment(modf, GlApi::WebGl2, &[], &NullSampler);
    assert!(alive.all_true());
    assert!((outputs[0][0].to_array()[0] + 2.0).abs() < 1e-6);
    assert!((outputs[0][1].to_array()[0] + 0.75).abs() < 1e-6);
}

#[test]
fn nested_same_name_macro_evaluates() {
    let src = r#"
precision highp float;
#define MAX(a, b) ((a) > (b) ? (a) : (b))
void main(){ gl_FragColor = vec4(float(MAX(MAX(1, 2), 3))); }
"#;
    let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &[], &NullSampler);
    assert!(alive.all_true());
    assert_eq!(outputs[0][0].to_array()[0], 3.0);
}

#[test]
fn depth_range_and_limit_constants_compile() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(gl_DepthRange.near + gl_DepthRange.far + gl_DepthRange.diff,
                   float(gl_MaxVertexAttribs + gl_MaxDrawBuffers), 0.0, 1.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let names: Vec<&str> = raw
        .reflection
        .uniforms
        .iter()
        .map(|uniform| uniform.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "gl_DepthRange.near",
            "gl_DepthRange.far",
            "gl_DepthRange.diff"
        ]
    );
    let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
    assert!(alive.all_true());
    assert!((outputs[0][0].to_array()[0] - 0.0).abs() < 1e-6);
    assert!((outputs[0][1].to_array()[0] - 20.0).abs() < 1e-6);
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[0.0, 1.0, 1.0], &NullSampler);
    assert!((outputs[0][0].to_array()[0] - 2.0).abs() < 1e-6);
}

#[test]
fn pack_and_unpack_unorm2x16_round_trip() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packUnorm2x16(vec2(0.25, 0.0));
  fragColor = vec4(unpackUnorm2x16(p), 0.0, 1.0);
}
"#;
    let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
    assert!(alive.all_true());
    let x = outputs[0][0].to_array()[0];
    let y = outputs[0][1].to_array()[0];
    assert!((x - 0.25).abs() < 1e-3, "{x}");
    assert!(y.abs() < 1e-6, "{y}");
}

/// Converts numeric test uniform values into raw VM lane bits for integer/bool types.
fn raw_uniform_slots(shader: &CompiledShader, values: &[f32]) -> Vec<f32> {
    let mut out = values.to_vec();
    for uniform in &shader.reflection.uniforms {
        let ty = uniform.ty;
        let convert: fn(f32) -> f32 = match ty {
            GlType::Int | GlType::IVec2 | GlType::IVec3 | GlType::IVec4 => {
                |v: f32| f32::from_bits((v as i32) as u32)
            }
            GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4 => {
                |v: f32| f32::from_bits(v as u32)
            }
            GlType::Bool | GlType::BVec2 | GlType::BVec3 | GlType::BVec4 => |v: f32| {
                if v != 0.0 {
                    f32::from_bits(u32::MAX)
                } else {
                    0.0
                }
            },
            _ => continue,
        };
        let lanes = ty.scalar_count();
        let stride = if uniform.array_stride != 0 {
            uniform.array_stride as usize
        } else {
            lanes
        };
        for i in 0..uniform.array_len as usize {
            let base = uniform.offset as usize + i * stride;
            for lane in 0..lanes {
                if let Some(slot) = out.get_mut(base + lane) {
                    *slot = convert(*slot);
                }
            }
        }
    }
    out
}

/// Compiles, optimizes and runs a fragment shader with `uniforms` bound.
fn run_fragment_uniforms(
    src: &str,
    api: GlApi,
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
) -> [[Lane16; 4]; MAX_MRT_OUTPUTS] {
    let raw = ok(src, ShaderStage::Fragment, api);
    let shader: CompiledShader = optimize_and_verify(raw).expect("optimizer accepts the shader");
    let uniforms = raw_uniform_slots(&shader, uniforms);
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &uniforms, samplers);
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let alive = vm.exec_fragment(
        &shader,
        &uniforms,
        samplers,
        &fragment_builtins(),
        &[],
        Lane16::all_ones(),
        &mut outputs,
    );
    assert!(alive.all_true());
    outputs
}

fn red_channel(src: &str, uniforms: &[f32]) -> f32 {
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, uniforms, &NullSampler);
    outputs[0][0].to_array()[0]
}

#[test]
fn lazy_ternary_with_texture_call_skips_untaken_arm() {
    let src = r#"#version 300 es
precision highp float;
uniform bool u_flag;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
float sampleShadow(vec2 uv) { return texture(u_tex, uv).r; }
void main() {
  float s = u_flag ? sampleShadow(v_uv) : 1.0;
  fragColor = vec4(vec3(s), 1.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskElse { .. })));
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPop)));
    let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
    assert!(compiled
        .ops
        .iter()
        .any(|op| matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. })));
    assert!(compiled
        .ops
        .iter()
        .any(|op| matches!(op, Op::MaskElse { .. })));
    assert!(compiled.ops.iter().any(|op| matches!(op, Op::MaskPop)));

    let samplers = RecordingSampler::new((1.0, 1.0));
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[0.0], &samplers);
    assert!(
        samplers.slots.borrow().is_empty(),
        "false u_flag must skip the sample"
    );
    for lane in outputs[0][0].to_array() {
        assert!((lane - 1.0).abs() < 1e-6, "false lane {lane}");
    }

    let samplers = RecordingSampler::new((1.0, 1.0));
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[f32::from_bits(u32::MAX)], &samplers);
    assert_eq!(
        samplers.slots.borrow().len(),
        4,
        "true u_flag samples each quad"
    );
    for lane in outputs[0][0].to_array() {
        assert!((lane - SAMPLE_COLOR[0]).abs() < 1e-6, "true lane {lane}");
    }
}

#[test]
fn lazy_ternary_with_texture_call_runs_only_taken_lanes() {
    let src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec4 v_data;
out vec4 fragColor;
float sampleShadow(vec2 uv) { return texture(u_tex, uv).r; }
void main() {
  float s = v_data.w > 0.5 ? sampleShadow(v_data.xy) : 1.0;
  fragColor = vec4(vec3(s), 1.0);
}
"#;
    let flags: [f32; 16] = core::array::from_fn(|i| match i {
        4 | 8..=11 => 1.0,
        _ => 0.0,
    });
    let inputs = [
        Lane16::zero(),
        Lane16::zero(),
        Lane16::zero(),
        Lane16::from_array(flags),
    ];
    let samplers = RecordingSampler::new((1.0, 1.0));
    let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    // Quad 0 is all false, quad 1 has one true lane, quad 2 is all true, quad 3 is all false.
    assert_eq!(samplers.slots.borrow().len(), 2, "only active quads sample");
    let got = outputs[0][0].to_array();
    for lane in 0..16 {
        let want = if flags[lane] > 0.5 {
            SAMPLE_COLOR[0]
        } else {
            1.0
        };
        assert!(
            (got[lane] - want).abs() < 1e-6,
            "lane {lane}: {} != {want}",
            got[lane]
        );
    }
}

#[test]
fn ternary_side_effects_mutate_only_the_taken_arm() {
    let src = r#"#version 300 es
precision highp float;
in float v_flag;
out vec4 fragColor;
void main() {
  float x = 0.0;
  float y = 0.0;
  bool c = v_flag > 0.5;
  float z = c ? (x += 1.0) : (y += 1.0);
  fragColor = vec4(x, y, z, 1.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskElse { .. })));
    assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPop)));
    let flags: [f32; 16] = core::array::from_fn(|i| if i % 2 == 0 { 1.0 } else { 0.0 });
    let (outputs, alive) = run_fragment(
        src,
        GlApi::WebGl2,
        &[Lane16::from_array(flags)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let xs = outputs[0][0].to_array();
    let ys = outputs[0][1].to_array();
    let zs = outputs[0][2].to_array();
    for lane in 0..16 {
        let (want_x, want_y) = if flags[lane] > 0.5 {
            (1.0, 0.0)
        } else {
            (0.0, 1.0)
        };
        assert!(
            (xs[lane] - want_x).abs() < 1e-6,
            "lane {lane} x={}",
            xs[lane]
        );
        assert!(
            (ys[lane] - want_y).abs() < 1e-6,
            "lane {lane} y={}",
            ys[lane]
        );
        assert!((zs[lane] - 1.0).abs() < 1e-6, "lane {lane} z={}", zs[lane]);
    }
}

#[test]
fn simple_math_ternary_stays_branchless_select() {
    let src = r#"#version 300 es
precision highp float;
in float a;
out vec4 fragColor;
void main() {
  vec4 c = a > 0.0 ? vec4(1.0) : vec4(0.0);
  float m = a > 0.0 ? max(a, 0.0) : 0.0;
  fragColor = c + vec4(vec3(m), 0.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(raw.ops.iter().any(|op| matches!(op, Op::Select { .. })));
    assert!(!raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop)));
    let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
    assert!(compiled
        .ops
        .iter()
        .any(|op| matches!(op, Op::Select { .. } | Op::VecSelect { .. })));
    assert!(!compiled.ops.iter().any(|op| matches!(
        op,
        Op::MaskPush { .. } | Op::IfCmp { .. } | Op::MaskElse { .. } | Op::MaskPop
    )));
}

#[test]
fn for_continue_skips_only_the_rest_of_that_iteration() {
    let skip_tail = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 8; i++) { if (i == 3) { continue; } acc += 1.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(skip_tail, &[]), 7.0);

    let keep_head = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 8; i++) { acc += 1.0; if (i == 3) { continue; } acc += 10.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(keep_head, &[]), 78.0);

    let nested = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 4; i++) { for (int j = 0; j < 9; j++) { if (j == 4) { continue; } acc += 1.0; } } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(nested, &[]), 32.0);
}

#[test]
fn for_continue_skips_only_the_rest_of_that_iteration_dynamic_bounds() {
    let skip_tail = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_n; i++) { if (i == 3) { continue; } acc += 1.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(skip_tail, &[8.0]), 7.0);

    let keep_head = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_n; i++) { acc += 1.0; if (i == 3) { continue; } acc += 10.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(keep_head, &[8.0]), 78.0);

    let nested = r#"#version 300 es
precision highp float;
uniform int u_outer;
uniform int u_inner;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_outer; i++) { for (int j = 0; j < u_inner; j++) { if (j == 4) { continue; } acc += 1.0; } } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(nested, &[4.0, 9.0]), 32.0);
}

#[test]
fn nested_constant_loops_share_one_unroll_budget() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float d = 0.0;
  for (int a = 0; a < 16; a++)
  for (int b = 0; b < 16; b++)
  for (int c = 0; c < 16; c++)
  for (int e = 0; e < 16; e++)
  for (int f = 0; f < 16; f++)
    d += float(a + b + c + e + f);
  fragColor = vec4(d, 0.0, 0.0, 1.0);
}
"#;
    match compile(src, ShaderStage::Fragment, GlApi::WebGl2) {
        Ok(raw) => assert!(raw.ops.len() <= MAX_RAW_OPS, "{} ops", raw.ops.len()),
        Err(e) => assert!(e.contains("ops"), "unexpected error: {e}"),
    }
}

#[test]
fn while_and_do_continue_skip_only_the_rest_of_that_iteration() {
    let while_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; int i = 0; while (i < 8) { if (i == 3) { i++; continue; } acc += 1.0; i++; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(while_src, &[]), 7.0);

    let do_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; int i = 0; do { i++; if (i == 4) { continue; } acc += 1.0; } while (i < 8); fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(do_src, &[]), 7.0);
}

#[test]
fn std140_block_members_carry_offsets_strides_and_layout_flag() {
    let src = r#"#version 300 es
precision highp float;
layout(std140) uniform U {
  mat2 m2;
  mat3 m3;
  float f4[4];
  vec2 v23[3];
  vec3 v32[2];
  mat3 m32[2];
} u;
out vec4 fragColor;
void main(){
  fragColor = vec4(u.m2[0].x + u.m3[0].x + u.f4[1] + u.v23[1].x + u.v32[1].x + u.m32[1][0].x, 0.0, 0.0, 1.0);
}
"#;
    let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let member = |name: &str| {
        fs.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    let expected = [
        ("U.m2", GlType::Mat2, 1u32, 0u16, 0u16),
        ("U.m3", GlType::Mat3, 1, 8, 0),
        ("U.f4", GlType::Float, 4, 20, 4),
        ("U.v23", GlType::Vec2, 3, 36, 4),
        ("U.v32", GlType::Vec3, 2, 48, 4),
        ("U.m32", GlType::Mat3, 2, 56, 12),
    ];
    for (name, ty, len, offset, stride) in expected {
        let u = member(name);
        assert_eq!(u.ty, ty, "{name} type");
        assert_eq!(u.array_len, len, "{name} length");
        assert_eq!(u.offset, offset, "{name} offset");
        assert_eq!(u.array_stride, stride, "{name} stride");
        assert!(u.is_std140, "{name} must be a std140 member");
    }
    assert_eq!(fs.reflection.uniform_f32_count, 80);

    let plain = r#"#version 300 es
precision highp float;
uniform vec3 u_light[2];
out vec4 fragColor;
void main(){ fragColor = vec4(u_light[1], 1.0); }
"#;
    let fs = ok(plain, ShaderStage::Fragment, GlApi::WebGl2);
    let light = fs
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_light")
        .expect("u_light");
    assert_eq!(
        light.array_stride, 0,
        "a packed uniform array has no std140 stride"
    );
    assert!(!light.is_std140);
}

#[test]
fn pack_and_unpack_half2x16_use_ieee_binary16() {
    let packed = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(float(packHalf2x16(vec2(1.0, 0.0))), 0.0, 0.0, 1.0); }
"#;
    assert_eq!(red_channel(packed, &[]), 15360.0, "half(1.0) is 0x3C00");

    let unpacked = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(unpackHalf2x16(0x3C00), 0.0, 1.0); }
"#;
    let outputs = run_fragment_uniforms(unpacked, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 1.0);
    assert_eq!(outputs[0][1].to_array()[0], 0.0);

    let roundtrip = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(unpackHalf2x16(packHalf2x16(vec2(0.5, -2.0))), 0.0, 1.0); }
"#;
    let outputs = run_fragment_uniforms(roundtrip, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 0.5);
    assert_eq!(outputs[0][1].to_array()[0], -2.0);

    let specials = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(
    float(packHalf2x16(vec2(0.0, 65504.0))),
    float(packHalf2x16(vec2(-0.0, 1e9))),
    unpackHalf2x16(0x7BFF).x,
    1.0);
}
"#;
    let outputs = run_fragment_uniforms(specials, GlApi::WebGl2, &[], &NullSampler);
    let max_half = outputs[0][0].to_array()[0];
    assert_eq!(
        max_half as u32, 0x7BFF_0000,
        "half(65504) is 0x7BFF in the high half"
    );
    let signed = outputs[0][1].to_array()[0];
    assert_eq!(
        signed as u32, 0x7C00_8000,
        "half(-0.0) is 0x8000 and overflow clamps to 0x7C00"
    );
    assert_eq!(
        outputs[0][2].to_array()[0],
        65504.0,
        "0x7BFF decodes to 65504"
    );
}

#[test]
fn unsigned_right_shift_is_logical() {
    // The breaker repro: `packHalf2x16(vec2(0.0, -1.0))` is 0xBC00_0000, so `>> 16u` is
    // 0xBC00 (48128) and not the 0xFFFF_BC00 an arithmetic shift sign-extends to.
    let inline = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(float(packHalf2x16(vec2(0.0, -1.0)) >> 16u), 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(inline, &[]), 48128.0);

    let declared = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packHalf2x16(vec2(0.0, -1.0));
  fragColor = vec4(float(p >> 16u), 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(declared, &[]), 48128.0);

    let vector = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uvec2 u = uvec2(0xBC000000u, 1u);
  fragColor = vec4(float(u.x >> 24u), float(u.y), 0.0, 1.0);
}
"#;
    let outputs = run_fragment_uniforms(vector, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(
        outputs[0][0].to_array()[0],
        188.0,
        "0xBC000000u >> 24u is 0x00BC"
    );
    assert_eq!(outputs[0][1].to_array()[0], 1.0);
}

#[test]
fn int_right_shift_still_sign_extends() {
    // Negative control: the same syntax on a signed literal keeps arithmetic semantics.
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int lo = -16 >> 2;
  int hi = int(0xBC000000) >> 24;
  fragColor = vec4(float(lo), float(hi), 0.0, 1.0);
}
"#;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], -4.0, "int(-16) >> 2 is -4");
    assert_eq!(
        outputs[0][1].to_array()[0],
        -68.0,
        "int(0xBC000000) >> 24 is 0xFFFF_FFBC"
    );
}

#[test]
fn unsigned_lowering_picks_the_logical_shift_opcode() {
    // The negative control for the tag propagation: the same expression on a signed operand
    // must still lower to the arithmetic `BitOp::Shr`, and only the unsigned one is `UShr`.
    let shifts = |src: &str| -> Vec<BitOp> {
        // The frontend's lowering is what the finding is about: the value tests below run
        // the same expressions through the optimizer and the VM.
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        raw.ops
            .iter()
            .filter_map(|op| match op {
                Op::BitBin { op, .. } => Some(*op),
                _ => None,
            })
            .collect()
    };
    let unsigned = r#"#version 300 es
precision highp float;
uniform uint u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0u) >> 24u), 0.0, 0.0, 1.0); }
"#;
    let found = shifts(unsigned);
    assert!(found.contains(&BitOp::UShr), "{found:?}");
    assert!(!found.contains(&BitOp::Shr), "{found:?}");

    let signed = r#"#version 300 es
precision highp float;
uniform int u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0) >> 24), 0.0, 0.0, 1.0); }
"#;
    let found = shifts(signed);
    assert!(found.contains(&BitOp::Shr), "{found:?}");
    assert!(!found.contains(&BitOp::UShr), "{found:?}");

    // The uniform path runs end to end: 0xBC000000u >> 24u is 188, not the sign-extended -68.
    let uniform = r#"#version 300 es
precision highp float;
uniform uint u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0u) >> 24u), 0.0, 0.0, 1.0); }
"#;
    let value = red_channel(uniform, &[0xBC00_0000u32 as f32]);
    assert_eq!(value, 188.0, "a uniform uint keeps its tag through `+`");
}

#[test]
fn unsigned_tag_survives_every_integer_expression() {
    // The five breaker W1 residuals: an arithmetic producer used to lose the `uint` tag, so
    // `>>` sign-extended and `(p + 0u) >> 24u` came out 0xFFFF_FFBC instead of 0xBC.
    let arithmetic = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = 0xBC000000u;
  fragColor = vec4(float((p + 0u) >> 24u), float((p * 1u) >> 24u),
                   float((p - 0u) >> 24u), float((~0u) >> 24u));
}
"#;
    let outputs = run_fragment_uniforms(arithmetic, GlApi::WebGl2, &[], &NullSampler);
    for (channel, want) in [(0, 188.0), (1, 188.0), (2, 188.0), (3, 255.0)] {
        assert_eq!(outputs[0][channel].to_array()[0], want, "channel {channel}");
    }

    // The hash idiom `(h * K) >> k`, plus the other producers the tag must cross: a product
    // overflowing into bit 31, `u - 1u`, `-u` and `u % m`. The VM holds integers in `f32`, so
    // `K` stays exactly representable here; a 32-bit `K` would lose its low byte.
    let producers = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint h = 0xBC000000u;
  uint hash = (h * 3u) >> 24u;
  uint diff = 0u - 1u;
  uint negated = -1u;
  fragColor = vec4(float(hash), float((0x8000u * 0x10000u) >> 16u),
                   float(diff >> 24u), float(negated >> 24u));
}
"#;
    let outputs = run_fragment_uniforms(producers, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(
        outputs[0][0].to_array()[0],
        52.0,
        "(0xBC000000u * 3u) >> 24u is 0x34"
    );
    assert_eq!(
        outputs[0][1].to_array()[0],
        32768.0,
        "0x80000000u >> 16u is 0x8000"
    );
    assert_eq!(
        outputs[0][2].to_array()[0],
        255.0,
        "(0u - 1u) >> 24u is 0xFF"
    );
    assert_eq!(outputs[0][3].to_array()[0], 255.0, "(-1u) >> 24u is 0xFF");

    let masked_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint masked = (0xBC000000u % 0xFFFFFFFFu) >> 24u;
  fragColor = vec4(float(masked), 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(masked_src, &[]), 188.0, "u % m keeps the tag");

    // A dynamic array index load and the two `?:` forms, which each allocate fresh lanes.
    let indexed = r#"#version 300 es
precision highp float;
uniform float u_sel;
out vec4 fragColor;
void main(){
  uint a[2];
  a[0] = 0xBC000000u;
  a[1] = 0u;
  uint idx = 0u;
  uint picked = (u_sel > 0.5) ? a[0] : 0u;
  fragColor = vec4(float(a[idx] >> 24u), float(picked >> 24u),
                   float(((u_sel > 0.5) ? a[0] : 0u) >> 24u), float(a[1] >> 24u));
}
"#;
    let outputs = run_fragment_uniforms(indexed, GlApi::WebGl2, &[0.75], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 188.0, "a[idx] >> 24u");
    assert_eq!(outputs[0][1].to_array()[0], 188.0, "?: into a uint");
    assert_eq!(outputs[0][2].to_array()[0], 188.0, "inline ?: >> 24u");
    assert_eq!(outputs[0][3].to_array()[0], 0.0, "the other array element");

    // Constructors, compound assignment and a `uvec` component all keep the type.
    let compound = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint q = 0u;
  q += 0xBC000000u;
  q >>= 28u;
  uvec2 v = uvec2(0xBC000000u, 0u);
  fragColor = vec4(float(q), float(uint(0xBC000000) >> 24u),
                   float(v.x >> 24u), float(uvec4(0xBC000000u).x >> 24u));
}
"#;
    let outputs = run_fragment_uniforms(compound, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 11.0, "q >>= 28u is 0xB");
    assert_eq!(outputs[0][1].to_array()[0], 188.0, "uint(...) >> 24u");
    assert_eq!(outputs[0][2].to_array()[0], 188.0, "uvec2 component >> 24u");
    assert_eq!(outputs[0][3].to_array()[0], 188.0, "uvec4 component >> 24u");
}

#[test]
fn signed_controls_keep_the_arithmetic_shift() {
    // Negative controls for the tag propagation: the same shapes on `int` stay arithmetic.
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int p = -1140850688;
  int a[2];
  a[0] = -16;
  a[1] = 0;
  int idx = 0;
  fragColor = vec4(float((p + 0) >> 24), float((p * 1) >> 24),
                   float((-16 % 3) >> 1), float(a[idx] >> 2));
}
"#;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(
        outputs[0][0].to_array()[0],
        -68.0,
        "int + int >> 24 is arithmetic"
    );
    assert_eq!(
        outputs[0][1].to_array()[0],
        -68.0,
        "int * int >> 24 is arithmetic"
    );
    assert_eq!(outputs[0][2].to_array()[0], -1.0, "(-16 % 3) >> 1 is -1");
    assert_eq!(outputs[0][3].to_array()[0], -4.0, "int array element >> 2");
}

#[test]
fn int_of_an_unsigned_value_wraps_to_signed() {
    // `int(0xBC000000u)` is -1140850688 per GLSL ES 3.00 §5.4.1, not +3154116608.
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int w = int(0xBC000000u);
  ivec2 pair = ivec2(uvec2(0x80000000u, 1u));
  fragColor = vec4(w < 0 ? 1.0 : 0.0, float(w), float(pair.x < 0 ? 1.0 : 0.0), float(pair.y));
}
"#;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 1.0, "int(0xBC000000u) < 0");
    assert_eq!(
        outputs[0][1].to_array()[0],
        -1140850688.0,
        "the wrapped value"
    );
    assert_eq!(
        outputs[0][2].to_array()[0],
        1.0,
        "ivec2(uvec2(0x80000000u)) < 0"
    );
    assert_eq!(
        outputs[0][3].to_array()[0],
        1.0,
        "a small element is unchanged"
    );
}

#[test]
fn texture_offset_fetch_offset_and_proj_lod_lower() {
    let offset_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = textureOffset(u_tex, v_uv, ivec2(1, 0)); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let inputs = [Lane16::splat_f32(0.5), Lane16::zero()];
    let (_, alive) = run_fragment(offset_src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    let us = samplers.us.borrow();
    assert!((us[0][0] - 0.625).abs() < 1e-6, "{us:?}");
    drop(us);

    let fetch_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = texelFetchOffset(u_tex, ivec2(1, 1), 0, ivec2(2, 0)); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(fetch_src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    let fetches = samplers.fetches.borrow();
    assert_eq!(fetches[0][0], 3, "{fetches:?}");
    drop(fetches);

    let proj_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = textureProjLod(u_tex, vec3(1.0, 0.5, 2.0), 2.0); }
"#;
    let samplers = RecordingSampler::new((8.0, 8.0));
    let (_, alive) = run_fragment(proj_src, GlApi::WebGl2, &inputs, &samplers);
    assert!(alive.all_true());
    let lods = samplers.lods.borrow();
    assert!((lods[0][0] - 2.0).abs() < 1e-6, "{lods:?}");
}

#[test]
fn loop_body_constant_reinitializes_each_iteration() {
    // `x = 1.0` at the top of the body runs every iteration, so acc = 3*1 + 2 + 4*1 = 9.
    // A dropped re-initialization would leave x = 2.0 after i == 3 and give 13.
    let uniform_for = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < u_n; i++) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(uniform_for, &[8.0]), 9.0);

    let constant_for = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < 8; i++) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(constant_for, &[]), 9.0);

    let uniform_while = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < u_n) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(uniform_while, &[8.0]), 9.0);

    let constant_while = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < 8) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(constant_while, &[]), 9.0);
}

#[test]
fn loop_continue_flag_rearms_each_iteration() {
    // The optimizer must keep the loop-top `Mov` that re-arms the `continue` gate; a
    // dropped re-arm would mask every lane after the first `continue`.
    let uniform_for = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < u_n; i++) {
    if (i == 3) { continue; }
    acc += 1.0;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(uniform_for, &[8.0]), 7.0);

    let uniform_while = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < u_n) {
    if (i == 3) { i++; continue; }
    acc += 1.0;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
    assert_eq!(red_channel(uniform_while, &[8.0]), 7.0);
}

// -- Wave 34 sampler, depth and bit-intrinsic coverage ----------------------------------

/// Register writes a `Mov`-style copy makes, for the contiguous-run assertions below.
fn copies_into(op: &Op, reg: u16) -> bool {
    match *op {
        Op::Mov { dst, .. } | Op::VecMov { dst, .. } | Op::VecMaskedMov { dst, .. } => dst == reg,
        _ => false,
    }
}

const DEPTH_FS: &str = r#"#version 300 es
precision highp float;
in float v_logDepth;
out vec4 fragColor;
void main() {
  float depth = log2(max(v_logDepth, 1e-6)) * 0.5;
  gl_FragDepth = depth;
  fragColor = vec4(vec3(depth), 1.0);
}
"#;

#[test]
fn gl_frag_depth_is_a_writable_float_output() {
    let fs = ok(DEPTH_FS, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(fs.reflection.writes_frag_depth);
    let depth = fs
        .ops
        .iter()
        .position(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH))
        .expect("gl_FragDepth stores to its own output slot");
    let color = fs
        .ops
        .iter()
        .position(|op| matches!(op, Op::ReturnVec4 { .. }))
        .expect("the color output retires the lanes");
    assert!(
        depth < color,
        "the depth store must precede the retiring color store"
    );

    // Negative control: a shader that never writes the builtin reports nothing.
    let plain = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(1.0); }
"#;
    let fs = ok(plain, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(!fs.reflection.writes_frag_depth);
    assert!(!fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH)));

    // A read of the write-only output is not a value.
    let read = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(gl_FragDepth); }
"#;
    let message = err(read, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(message.contains("gl_FragDepth"), "{message}");
}

#[test]
fn frag_depth_extension_is_the_same_output() {
    let fs = ok(
        r#"#extension GL_EXT_frag_depth : enable
precision highp float;
varying vec2 v_uv;
void main() {
  gl_FragDepthEXT = 1.0 / max(v_uv.y + 0.01, 0.01) * 0.5;
  gl_FragColor = vec4(vec3(0.5), 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    assert!(fs.reflection.writes_frag_depth);
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH)));
}

#[test]
fn cube_lod_lookups_use_the_explicit_level() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
uniform samplerCube u_env;
uniform vec3 u_dir;
out vec4 fragColor;
void main() {
  fragColor = textureLod(u_env, u_dir.yxz, 2.0) + textureCubeLod(u_env, u_dir.zxy, 3.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    let lod: Vec<(u16, u16)> = fs
        .ops
        .iter()
        .filter_map(|op| match *op {
            Op::SampleCubeLod { dir, lod, .. } => Some((dir, lod)),
            _ => None,
        })
        .collect();
    assert_eq!(
        lod.len(),
        2,
        "textureLod and textureCubeLod both use the LOD op"
    );
    for &(dir, _) in &lod {
        // A swizzled direction is not already consecutive, so the lowering copies it.
        assert!(
            copies_into_regs(&fs.ops, dir),
            "the direction sits in 3 contiguous registers"
        );
    }
    assert_ne!(lod[0].1, lod[1].1, "each call keeps its own mip level");
}

fn copies_into_regs(ops: &[Op], base: u16) -> bool {
    (1..3).all(|k| ops.iter().any(|op| copies_into(op, base + k)))
}

#[test]
fn sampler3d_and_2darray_lookups_lower() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
uniform highp sampler3D u_lut;
uniform highp sampler2DArray u_cascades;
uniform float u_size;
out vec4 fragColor;
void main() {
  vec3 uvw = clamp(vec3(u_size), 0.0, 1.0);
  vec4 lut = texture(u_lut, uvw);
  vec4 lod = textureLod(u_lut, uvw, 1.0);
  vec4 arr = texture(u_cascades, vec3(uvw.xy, 2.0));
  vec4 arrLod = textureLod(u_cascades, vec3(uvw.xy, 1.0), 0.5);
  ivec3 dims = textureSize(u_lut, 0);
  fragColor = lut + lod + arr + arrLod + vec4(vec3(dims), 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    let kinds: Vec<&str> = fs
        .reflection
        .uniforms
        .iter()
        .filter(|u| u.sampler_slot.is_some())
        .map(|u| {
            if u.ty == GlType::Sampler3D {
                "3d"
            } else {
                "array"
            }
        })
        .collect();
    assert_eq!(kinds, ["3d", "array"]);
    assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample3D { .. })));
    assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample3DLod { .. })));
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::Sample2DArray { .. })));
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::Sample2DArrayLod { .. })));
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::TextureSize3D { .. })));
    assert!(
        needs_quad_neighbours(&fs.ops),
        "the implicit-LOD array and 3D lookups read lanes"
    );

    // Negative control: a 2D sampler still reports an `ivec2` size.
    let flat = ok(
        r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
out vec4 fragColor;
void main() { ivec2 d = textureSize(u_tex, 0); fragColor = vec4(vec2(d), 0.0, 1.0); }
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(flat
        .ops
        .iter()
        .any(|op| matches!(op, Op::TextureSize2D { .. })));
    assert!(!flat
        .ops
        .iter()
        .any(|op| matches!(op, Op::TextureSize3D { .. })));
}

#[test]
fn sampler2dshadow_compares_depth() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
uniform highp sampler2DShadow u_shadow;
in vec3 v_pos;
out vec4 fragColor;
void main() {
  float a = texture(u_shadow, vec3(0.5, 0.5, v_pos.z));
  float b = textureProj(u_shadow, vec4(1.0, 1.0, v_pos.z, 2.0));
  float c = textureOffset(u_shadow, vec3(0.5, 0.5, v_pos.z), ivec2(1, -1));
  ivec2 size = textureSize(u_shadow, 0);
  fragColor = vec4(a + b + c + float(size.x), 0.0, 0.0, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert_eq!(fs.reflection.uniforms[0].ty, GlType::Sampler2DShadow);
    assert_eq!(
        fs.ops
            .iter()
            .filter(|op| matches!(op, Op::Sample2DShadow { .. }))
            .count(),
        3,
        "texture, textureProj and textureOffset each compare once"
    );
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::TextureSize2D { .. })));
    // The projective form divides by `w` before comparing.
    assert!(fs.ops.iter().any(|op| matches!(op, Op::Div { .. })));

    // Cube and 2D-array shadow samplers compile to their dedicated depth-comparison ops.
    let cube = ok(
        r#"#version 300 es
precision highp float;
uniform highp samplerCubeShadow u_shadow;
out vec4 fragColor;
void main() { fragColor = vec4(texture(u_shadow, vec4(0.0, 0.0, 1.0, 0.5))); }
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(
        cube.ops
            .iter()
            .any(|op| matches!(op, Op::SampleCubeShadow { .. })),
        "samplerCubeShadow must emit SampleCubeShadow"
    );
    let array = ok(
        r#"#version 300 es
precision highp float;
uniform highp sampler2DArrayShadow u_shadow;
out vec4 fragColor;
void main() { fragColor = vec4(texture(u_shadow, vec4(0.5, 0.5, 1.0, 0.5))); }
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(
        array
            .ops
            .iter()
            .any(|op| matches!(op, Op::Sample2DArrayShadow { .. })),
        "sampler2DArrayShadow must emit Sample2DArrayShadow"
    );
}

#[test]
fn integer_samplers_fetch_texels() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
uniform highp isampler2D u_ids;
uniform highp usampler2D u_counts;
in vec2 v_uv;
out vec4 fragColor;
void main() {
  ivec2 size = textureSize(u_ids, 0);
  ivec2 p = ivec2(v_uv * 64.0);
  ivec4 id = texelFetch(u_ids, clamp(p, ivec2(0), size - 1), 0);
  uvec4 count = texelFetch(u_counts, p, 0);
  fragColor = vec4(float(id.r & 0xFF) / 255.0, float(count.g) / 4096.0, 0.0, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert_eq!(fs.reflection.uniforms[0].ty, GlType::ISampler2D);
    assert_eq!(fs.reflection.uniforms[1].ty, GlType::USampler2D);
    assert_eq!(
        fs.ops
            .iter()
            .filter(|op| matches!(op, Op::TexelFetch2D { .. }))
            .count(),
        2
    );
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::TextureSize2D { .. })));
    assert!(
        !needs_quad_neighbours(&fs.ops),
        "a texel fetch reads no neighbouring lanes"
    );
}

#[test]
fn texture_size_on_unsigned_sampler_returns_signed_ivec() {
    ok(
        r#"#version 300 es
precision highp float;
uniform highp usampler2D u_mask;
out vec4 fragColor;
void main() {
  ivec2 sz = textureSize(u_mask, 0);
  fragColor = vec4(float(sz.x), float(sz.y), 0.0, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    let e = err(
        r#"#version 300 es
precision highp float;
uniform highp usampler2D u_mask;
out vec4 fragColor;
void main() {
  uvec2 sz = textureSize(u_mask, 0);
  fragColor = vec4(float(sz.x), 0.0, 0.0, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(e.contains("unsigned"), "{e}");
}

#[test]
fn bit_intrinsics_lower_to_bit_ops() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  uint bits = uint(gl_FragCoord.x) * 2654435761u;
  int ones = bitCount(bits);
  int msb = findMSB(max(bits, 1u));
  int smsb = findMSB(int(bits));
  int lsb = findLSB(max(bits, 1u));
  uint reversed = bitfieldReverse(bits);
  uint field = bitfieldExtract(bits, 8, 8);
  uint inserted = bitfieldInsert(bits, 0xABu, 4, 8);
  uint bits_packed = packSnorm4x8(vec4(0.5, -0.5, 0.0, 1.0));
  vec4 unpacked = unpackSnorm4x8(bits_packed);
  fragColor = vec4(float(ones + msb + lsb + int(reversed & 255u) + int(field) + int(inserted & 255u)),
                   unpacked.x, unpacked.y, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    let count = |op: BitUnOp| {
        fs.ops
            .iter()
            .filter(|o| matches!(o, Op::BitUn { op: found, .. } if *found == op))
            .count()
    };
    assert_eq!(count(BitUnOp::BitCount), 1);
    assert_eq!(count(BitUnOp::FindLsb), 1);
    assert_eq!(
        count(BitUnOp::FindMsbU),
        1,
        "a uint operand uses the logical form"
    );
    assert_eq!(
        count(BitUnOp::FindMsb),
        1,
        "an int operand uses the signed form"
    );
    assert_eq!(count(BitUnOp::BitfieldReverse), 1);
    let extract: Vec<bool> = fs
        .ops
        .iter()
        .filter_map(|op| match *op {
            Op::BitfieldExtract { signed, .. } => Some(signed),
            _ => None,
        })
        .collect();
    assert_eq!(
        extract,
        [false, true, true, true, true],
        "uint bitfieldExtract is unsigned and unpackSnorm4x8 extracts four signed lanes"
    );
    assert!(fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::BitfieldInsert { .. })));
    assert!(
        fs.ops
            .iter()
            .any(|op| matches!(op, Op::BitBin { op: BitOp::Shl, .. })),
        "packSnorm4x8 shifts digits into place"
    );

    // Negative control: a signed operand sign-extends.
    let signed = ok(
        r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(float(bitfieldExtract(-1, 8, 8))); }
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    let signed_flags: Vec<bool> = signed
        .ops
        .iter()
        .filter_map(|op| match *op {
            Op::BitfieldExtract { signed, .. } => Some(signed),
            _ => None,
        })
        .collect();
    assert_eq!(signed_flags, [true]);

    // Negative control: the intrinsics need integers.
    let float_arg = err(
        r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(float(bitCount(1.5))); }
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(float_arg.contains("integer"), "{float_arg}");
}

#[test]
fn frexp_and_ldexp_lower_to_exponent_math() {
    let fs = ok(
        r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  int e;
  float m = frexp(8.0, e);
  fragColor = vec4(m, ldexp(0.5, e), 0.0, 1.0);
}
"#,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(
        fs.ops.iter().any(|op| matches!(op, Op::Log2 { .. })),
        "frexp splits at log2"
    );
    assert_eq!(
        fs.ops
            .iter()
            .filter(|op| matches!(op, Op::Exp2 { .. }))
            .count(),
        2,
        "one exp2 scales the significand, one scales ldexp"
    );
}

#[test]
fn essl100_rejects_the_new_texture_types() {
    let message = err(
        "precision highp float;\nuniform sampler3D u_lut;\nvoid main(){gl_FragColor=vec4(1.0);}",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    assert!(message.contains("GLSL ES 3.00"), "{message}");
}

/// `fN` calls `f(N-1)` twice, so a naive inliner runs 2^31 bodies. The eager inline cap must
/// abort in milliseconds instead (audit P0-1).
#[test]
fn diamond_call_graph_fails_fast() {
    let mut src = String::from(
        "#version 300 es\nprecision highp float;\nout vec4 fragColor;\n\
             float f0(float x) { return x; }\n",
    );
    for n in 1..=30 {
        src.push_str(&format!(
            "float f{n}(float x) {{ return f{}(x) + f{}(x); }}\n",
            n - 1,
            n - 1
        ));
    }
    src.push_str("void main() { fragColor = vec4(f30(1.0)); }\n");
    let start = std::time::Instant::now();
    let message = compile(&src, ShaderStage::Fragment, GlApi::WebGl2).expect_err("must abort");
    let elapsed = start.elapsed();
    println!("aborted after {elapsed:?}: {message}");
    assert!(
        elapsed < std::time::Duration::from_millis(50),
        "took {elapsed:?}: {message}"
    );
    assert!(message.contains("inline"), "{message}");
}

/// An array whose true lane count overflows the register file is rejected at its declaration
/// instead of sliced out of bounds by `Val::part` (audit P0-2).
#[test]
fn oversized_local_array_is_rejected_without_panicking() {
    let direct = r#"#version 300 es
struct S { vec4 a[16]; };
void main() { S s[1025]; gl_Position = s[1024].a[0]; }
"#;
    let message = err(direct, ShaderStage::Vertex, GlApi::WebGl2);
    assert!(
        message.contains("needs more than 65535 scalar registers"),
        "{message}"
    );

    let dynamic = r#"#version 300 es
uniform int i;
struct S { vec4 a[16]; };
void main() { S s[1025]; S t = s[i]; gl_Position = t.a[0]; }
"#;
    let message = err(dynamic, ShaderStage::Vertex, GlApi::WebGl2);
    assert!(
        message.contains("needs more than 65535 scalar registers"),
        "{message}"
    );

    // Negative control: the largest array that still fits stays compilable.
    let fits = r#"#version 300 es
struct S { vec4 a[16]; };
void main() { S s[1023]; gl_Position = s[1022].a[0]; }
"#;
    let shader = ok(fits, ShaderStage::Vertex, GlApi::WebGl2);
    assert!(
        shader.num_regs >= 1023 * 64,
        "{} registers",
        shader.num_regs
    );
}

#[test]
fn fast_path_matches_preprocessor_tokens_and_fallbacks() {
    let fast_cases = [
        "#version 300 es\nprecision highp float;\nvoid main(){gl_FragColor=vec4(1.0);}",
        concat!(
            "#version 100\n#pragma optimize(on)\n",
            "precision mediump float;\nvoid main(){}"
        ),
        "precision highp float;\nvoid main(){float x=1.0;}",
        "/* a */\nvoid main(){}",
    ];
    for src in fast_cases {
        assert!(fast_source(src).is_some(), "{src}");
        let slow = crate::shader::preprocess::preprocess(src, 300).expect("preprocess");
        let slow_toks = lex_sized(&slow, false).expect("slow lex");
        let (text, strip, _, _) =
            prepare_source(src, 300, ShaderExtensions::all(), 1024).expect("prepare");
        let fast_toks = lex_sized(&text, strip).expect("fast lex");
        assert_eq!(fast_toks.toks, slow_toks.toks, "{src}");
        assert_eq!(fast_toks.lines, slow_toks.lines, "{src}");
    }
    let slow_cases = [
        "#version 100\n#extension GL_EXT_x : enable\nvoid main(){}",
        "\n  #extension GL_EXT_x : enable\nvoid main(){}",
        "#define X 1\nvoid main(){}",
        "#if 1\nvoid main(){}\n#endif",
        "#unknown directive\nvoid main(){}",
        "void main(){}\n#version 300 es",
        "// #define X\nvoid main(){}",
        "/* x */ #version 300 es\nvoid main(){}",
        "#version 100\n#line 7\n#pragma optimize(on)\nprecision mediump float;\nvoid main(){}",
        "precision mediump float;\nfloat x = float(__LINE__);\nvoid main(){}",
        "precision mediump float;\nfloat x = float(GL_ES);\nvoid main(){}",
    ];
    for src in slow_cases {
        assert!(fast_source(src).is_none(), "{src}");
    }
    // `0u` is rewritten only for ES 3.00, so that version takes the preprocessor path.
    assert!(matches!(
        prepare_source("uint x = 0u;\n", 300, ShaderExtensions::all(), 1024)
            .expect("prepare")
            .0,
        Cow::Owned(_)
    ));
    assert!(matches!(
        prepare_source("uint x = 0u;\n", 100, ShaderExtensions::all(), 256)
            .expect("prepare")
            .0,
        Cow::Borrowed(_)
    ));
}

#[test]
fn switch_without_fallthrough_lowers_to_if_chain() {
    let switch_src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  int idx = int(vSel);
  vec3 acc = vec3(vUv, 0.0);
  switch (idx) {
    case 0:
      acc += vec3(0.1, 0.0, 0.0);
      break;
    case 1:
    case 2:
      acc *= 0.5;
      break;
    default:
      acc += vec3(0.0, 0.1, 0.0);
      break;
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let chain_src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  int idx = int(vSel);
  vec3 acc = vec3(vUv, 0.0);
  if (idx == 0) {
    acc += vec3(0.1, 0.0, 0.0);
  } else if (idx == 1 || idx == 2) {
    acc *= 0.5;
  } else {
    acc += vec3(0.0, 0.1, 0.0);
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let raw = ok(switch_src, ShaderStage::Fragment, GlApi::WebGl2);
    let eq = raw
        .ops
        .iter()
        .filter(|op| {
            matches!(
                op,
                Op::IntBin {
                    op: IntBinOp::Eq,
                    ..
                }
            )
        })
        .count();
    assert_eq!(eq, 3, "one comparison per distinct case value");
    let masks = raw
        .ops
        .iter()
        .filter(|op| matches!(op, Op::MaskPush { .. }))
        .count();
    assert_eq!(masks, 2, "one mask per case group, with no flag lowering");
    assert!(
        !raw.ops
            .iter()
            .any(|op| matches!(op, Op::And { .. } | Op::Not { .. } | Op::Select { .. })),
        "{:?}",
        raw.ops
    );
    let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
    assert!(compiled
        .ops
        .iter()
        .any(|op| matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. })));
    assert!(!compiled
        .ops
        .iter()
        .any(|op| matches!(op, Op::Select { .. } | Op::VecSelect { .. })));

    let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 3.0][i % 4]);
    let uv_x: [f32; 16] = core::array::from_fn(|i| i as f32 * 0.0625);
    let uv_y: [f32; 16] = core::array::from_fn(|i| 1.0 - i as f32 * 0.0625);
    let inputs = [
        Lane16::from_array(sel),
        Lane16::from_array(uv_x),
        Lane16::from_array(uv_y),
    ];
    let run = |src: &str| {
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        let shader = optimize_and_verify(raw).expect("optimizer accepts the shader");
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &fragment_builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        assert!(alive.all_true());
        outputs
    };
    let got = run(switch_src);
    let want = run(chain_src);
    for c in 0..4 {
        assert_eq!(got[0][c].to_array(), want[0][c].to_array(), "channel {c}");
    }
    for lane in 0..16 {
        let (x, y) = (uv_x[lane], uv_y[lane]);
        let (r, g) = match lane % 4 {
            0 => (x + 0.1, y),
            1 | 2 => (x * 0.5, y * 0.5),
            _ => (x, y + 0.1),
        };
        assert!(
            (got[0][0].to_array()[lane] - r).abs() < 1e-6,
            "lane {lane} red"
        );
        assert!(
            (got[0][1].to_array()[lane] - g).abs() < 1e-6,
            "lane {lane} green"
        );
    }
}

#[test]
fn switch_fallthrough_and_conditional_break_keep_flag_lowering() {
    let fallthrough = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r += 1.0;
    case 1:
      r += 2.0;
      break;
    default:
      r += 4.0;
      break;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
    let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 5.0][i % 4]);
    let (outputs, alive) = run_fragment(
        fallthrough,
        GlApi::WebGl2,
        &[Lane16::from_array(sel)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let got = outputs[0][0].to_array();
    let want = sel.map(|s| match s as i32 {
        0 => 3.0,
        1 => 2.0,
        _ => 4.0,
    });
    for lane in 0..16 {
        assert!(
            (got[lane] - want[lane]).abs() < 1e-6,
            "lane {lane}: {} != {}",
            got[lane],
            want[lane]
        );
    }

    let conditional_break = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in float vFlag;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      if (vFlag > 0.5) break;
      r = 5.0;
      break;
    case 1:
      r = 7.0;
      break;
    default:
      r = 9.0;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
    let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 0.0][i % 4]);
    let flag: [f32; 16] = core::array::from_fn(|i| if i % 8 < 4 { 1.0 } else { 0.0 });
    let (outputs, alive) = run_fragment(
        conditional_break,
        GlApi::WebGl2,
        &[Lane16::from_array(sel), Lane16::from_array(flag)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let got = outputs[0][0].to_array();
    for lane in 0..16 {
        let want = match (sel[lane] as i32, flag[lane] > 0.5) {
            (0, true) => 0.0,
            (0, false) => 5.0,
            (1, _) => 7.0,
            _ => 9.0,
        };
        assert!(
            (got[lane] - want).abs() < 1e-6,
            "lane {lane}: {} != {want}",
            got[lane]
        );
    }
}

#[test]
fn switch_default_order_and_last_body_without_break_lower_cleanly() {
    let middle_default = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r = 1.0;
      break;
    default:
      r = 2.0;
      break;
    case 3:
      r = 3.0;
      break;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
    let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 3.0, 9.0][i % 4]);
    let (outputs, alive) = run_fragment(
        middle_default,
        GlApi::WebGl2,
        &[Lane16::from_array(sel)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let got = outputs[0][0].to_array();
    for lane in 0..16 {
        let want = match sel[lane] as i32 {
            0 => 1.0,
            3 => 3.0,
            _ => 2.0,
        };
        assert!(
            (got[lane] - want).abs() < 1e-6,
            "lane {lane}: {} != {want}",
            got[lane]
        );
    }
    let raw = ok(middle_default, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(
        raw.ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::IntBin {
                    op: IntBinOp::Eq,
                    ..
                }
            ))
            .count(),
        2
    );
    assert_eq!(
        raw.ops
            .iter()
            .filter(|op| matches!(op, Op::MaskPush { .. }))
            .count(),
        2
    );
    assert!(!raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::And { .. } | Op::Not { .. })));

    let no_break_last = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r = 4.0;
      break;
    default:
      r = 8.0;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
    let sel: [f32; 16] = core::array::from_fn(|i| if i % 2 == 0 { 0.0 } else { 5.0 });
    let (outputs, alive) = run_fragment(
        no_break_last,
        GlApi::WebGl2,
        &[Lane16::from_array(sel)],
        &NullSampler,
    );
    assert!(alive.all_true());
    let got = outputs[0][0].to_array();
    for lane in 0..16 {
        let want = if sel[lane] == 0.0 { 4.0 } else { 8.0 };
        assert!(
            (got[lane] - want).abs() < 1e-6,
            "lane {lane}: {} != {want}",
            got[lane]
        );
    }
    let raw = ok(no_break_last, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(
        raw.ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::IntBin {
                    op: IntBinOp::Eq,
                    ..
                }
            ))
            .count(),
        1
    );
    assert_eq!(
        raw.ops
            .iter()
            .filter(|op| matches!(op, Op::MaskPush { .. }))
            .count(),
        1
    );
}

#[test]
fn switch_early_return_and_continue_in_clean_bodies_stay_gated() {
    let src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
float pick(int x) {
  switch (x) {
    case 0:
      return 1.0;
    case 1:
      break;
    default:
      return 2.0;
  }
  return 3.0;
}
void main() {
  int sel = int(vSel);
  float acc = 0.0;
  for (int i = 0; i < 4; i++) {
    switch (sel) {
      case 0:
        continue;
      case 1:
        acc += 10.0;
        break;
      default:
        acc += 1.0;
        break;
    }
    acc += 100.0;
  }
  fragColor = vec4(pick(sel), acc, 0.0, 1.0);
}"#;
    let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 1.0][i % 4]);
    let (outputs, alive) =
        run_fragment(src, GlApi::WebGl2, &[Lane16::from_array(sel)], &NullSampler);
    assert!(alive.all_true());
    let picked = outputs[0][0].to_array();
    let acc = outputs[0][1].to_array();
    for lane in 0..16 {
        let (want_pick, want_acc) = match sel[lane] as i32 {
            0 => (1.0, 0.0),
            1 => (3.0, 440.0),
            _ => (2.0, 404.0),
        };
        assert!((picked[lane] - want_pick).abs() < 1e-6, "lane {lane} pick");
        assert!(
            (acc[lane] - want_acc).abs() < 1e-6,
            "lane {lane} acc {}",
            acc[lane]
        );
    }
}

#[test]
fn constant_loop_unrolls_uniform_array_and_dynamic_index_matches() {
    let unrolled_src = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let dynamic_src = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
uniform int uN;
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < uN; i++) {
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let unrolled_raw = ok(unrolled_src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(!unrolled_raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoadUniformIndexed { .. })));
    let dynamic_raw = ok(dynamic_src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(dynamic_raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoadUniformIndexed { .. })));

    let lights: [f32; 12] = core::array::from_fn(|i| 0.25 + i as f32 * 0.125);
    let unrolled = run_fragment_uniforms(unrolled_src, GlApi::WebGl2, &lights, &NullSampler);
    let mut four = lights.to_vec();
    four.push(4.0);
    let dynamic = run_fragment_uniforms(dynamic_src, GlApi::WebGl2, &four, &NullSampler);
    for c in 0..4 {
        assert_eq!(
            dynamic[0][c].to_array(),
            unrolled[0][c].to_array(),
            "channel {c}"
        );
    }
    let mut three = lights.to_vec();
    three.push(3.0);
    let dynamic = run_fragment_uniforms(dynamic_src, GlApi::WebGl2, &three, &NullSampler);
    let mut want = [0.0f32; 3];
    for i in 0..3 {
        for c in 0..3 {
            want[c] += lights[i * 3 + c];
        }
    }
    for c in 0..3 {
        assert!(
            (dynamic[0][c].to_array()[0] - want[c]).abs() < 1e-6,
            "channel {c}"
        );
    }

    // Negative controls: `break` and a mutated loop variable both stay rolled.
    let with_break = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    if (i == 2) break;
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let raw = ok(with_break, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoopPush { .. } | Op::LoopEnd { .. })));
    let out = run_fragment_uniforms(with_break, GlApi::WebGl2, &lights, &NullSampler);
    for c in 0..3 {
        let want = lights[c] + lights[3 + c];
        assert!(
            (out[0][c].to_array()[0] - want).abs() < 1e-6,
            "break channel {c}"
        );
    }

    let mutated = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    i += 1;
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
    let raw = ok(mutated, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoopPush { .. } | Op::LoopEnd { .. })));
    let out = run_fragment_uniforms(mutated, GlApi::WebGl2, &lights, &NullSampler);
    for c in 0..3 {
        let want = lights[3 + c] + lights[9 + c];
        assert!(
            (out[0][c].to_array()[0] - want).abs() < 1e-6,
            "mutated channel {c}"
        );
    }
}

#[test]
fn integer_bitwise_lowering_adds_no_conversions() {
    let src = r#"#version 300 es
precision highp float;
precision highp int;
uniform int uA;
uniform int uB;
out vec4 fragColor;
void main() {
  int a = uA;
  int b = uB;
  int c = (a << 3) | (b >> 5);
  fragColor = vec4(float(c & 255), 0.0, 0.0, 1.0);
}"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(!raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::Trunc { .. } | Op::BitCast { .. })));
    let bits = raw
        .ops
        .iter()
        .filter(|op| matches!(op, Op::BitBin { .. }))
        .count();
    assert_eq!(bits, 4, "Shl, Shr, Or and And lower directly");
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[1.0, 64.0], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 10.0);
}

#[test]
fn implicit_int_float_and_scalar_float_conversions_are_rejected() {
    for src in [
        "precision highp float;\nvoid main(){ float x = 1; gl_FragColor = vec4(x); }",
        "precision highp float;\nvoid main(){ float x = 1.0 + 2; gl_FragColor = vec4(x); }",
        "precision highp float;\nvoid main(){ vec2 x = vec2(1.0) + 1; gl_FragColor = vec4(x, 0.0, 1.0); }",
        "precision highp float;\nfloat f(){ return 1; }\nvoid main(){ gl_FragColor = vec4(f()); }",
        "precision highp float;\nvoid main(){ if (1) {} gl_FragColor = vec4(1.0); }",
        "precision highp float;\nvoid main(){ while (1) {} gl_FragColor = vec4(1.0); }",
        "precision highp float;\nvoid main(){ vec3 v = 1.0; gl_FragColor = vec4(v, 1.0); }",
        "precision highp float;\nvoid main(){ vec3 v = vec3(0.0); v = 1.0; gl_FragColor = vec4(v, 1.0); }",
        "precision highp float;\nfloat f(float x){ return x; }\nvoid main(){ gl_FragColor = vec4(f(1)); }",
        "precision highp float;\nvoid main(){ bool b = 1 == 1.0; gl_FragColor = vec4(b ? 1.0 : 0.0); }",
        "precision highp float;\nvoid main(){ bool b = 1 < 1.0; gl_FragColor = vec4(b ? 1.0 : 0.0); }",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(!e.is_empty(), "{e}");
    }

    ok(
        "precision highp float;\nvoid main(){ float x = float(1); gl_FragColor = vec4(x); }",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    ok(
        "precision highp float;\nvoid main(){ vec3 v = vec3(1); v += 1.0; gl_FragColor = vec4(clamp(v, 0.0, 1.0), 1.0); }",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    let ldexp_src = "#version 300 es\nprecision highp float;\nout vec4 fragColor;\nvoid main(){ fragColor = vec4(ldexp(1.0, 2), 0.0, 0.0, 1.0); }\n";
    let out = run_fragment_uniforms(ldexp_src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 4.0, "ldexp(1.0, 2)");
}

#[test]
fn zero_argument_constructors_are_rejected() {
    for src in [
        "precision highp float;\nvoid main(){ vec2 v = vec2(); gl_FragColor = vec4(v, 0.0, 1.0); }",
        "precision highp float;\nvoid main(){ mat3 m = mat3(); gl_FragColor = vec4(1.0); }",
        "precision highp float;\nvoid main(){ float x = float(); gl_FragColor = vec4(x); }",
        "precision highp float;\nvoid main(){ int x = int(); gl_FragColor = vec4(float(x)); }",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("at least one argument"), "{e}");
    }
    ok(
        "precision highp float;\nvoid main(){ vec2 v = vec2(0.0); gl_FragColor = vec4(v, 0.0, 1.0); }",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
}

#[test]
fn matrix_compound_assignment_accepts_float_but_not_int() {
    for op in ["+=", "-=", "/=", "*="] {
        let src = format!(
            "#version 300 es\nprecision highp float;\nout vec4 fragColor;\nvoid main(){{ mat2 m = mat2(2.0, 0.0, 0.0, 2.0); m {op} 2.0; fragColor = vec4(m[0].x, 0.0, 0.0, 1.0); }}\n"
        );
        let raw = ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
        if op == "+=" {
            let shader = optimize_and_verify(raw).expect("optimizes");
            let mut vm = ShaderVm::new();
            vm.init_draw(&shader, &[], &NullSampler);
            let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let alive = vm.exec_fragment(
                &shader,
                &[],
                &NullSampler,
                &fragment_builtins(),
                &[],
                Lane16::all_ones(),
                &mut outputs,
            );
            assert!(alive.all_true());
            assert_eq!(outputs[0][0].to_array()[0], 4.0, "m += 2.0");
        }
        let bad = src.replace(" 2.0;", " 2;");
        let e = err(&bad, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(
            e.contains("cannot convert") || e.contains("mismatched"),
            "{op}: {e}"
        );
    }
}

#[test]
fn essl100_allows_es3_words_as_identifiers_while_essl300_rejects_them() {
    let es1 = r#"precision highp float;
struct mat2x2 { float x; };
struct isampler3D { float y; };
float uint(float layout) { return layout; }
float centroid(float smooth) { return smooth; }
void main() {
  mat2x2 a = mat2x2(1.0);
  isampler3D b = isampler3D(2.0);
  float layout = uint(a.x);
  float smooth = centroid(b.y);
  gl_FragColor = vec4(layout, smooth, 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(es1, GlApi::WebGl1, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 1.0);
    assert_eq!(out[0][1].to_array()[0], 2.0);

    for name in [
        "uint",
        "layout",
        "mat2x2",
        "isampler3D",
        "centroid",
        "smooth",
    ] {
        let src = format!(
            "#version 300 es\nprecision highp float;\nout vec4 fragColor;\nfloat {name};\nvoid main() {{ fragColor = vec4(1.0); }}\n"
        );
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("reserved"), "{name}: {e}");
    }
    let struct_err = err(
        "#version 300 es\nprecision highp float;\nstruct mat2x2 { float x; };\nout vec4 fragColor;\nvoid main() { fragColor = vec4(1.0); }\n",
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(struct_err.contains("reserved"), "{struct_err}");
    let fn_err = err(
        "#version 300 es\nprecision highp float;\nvoid layout() {}\nout vec4 fragColor;\nvoid main() { layout(); fragColor = vec4(1.0); }\n",
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(fn_err.contains("reserved"), "{fn_err}");
}

#[test]
fn reserved_and_invalid_identifiers_are_rejected_in_essl100() {
    for name in [
        "attribute",
        "flat",
        "double",
        "half",
        "gl_foo",
        "webgl_foo",
        "_webgl_foo",
        "input",
        "output",
    ] {
        let src = format!(
            "precision highp float;\nfloat {name};\nvoid main() {{ gl_FragColor = vec4(1.0); }}\n"
        );
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("reserved"), "{name}: {e}");
    }
    for name in ["foo__bar", "g__Foo"] {
        let src = format!(
            "precision highp float;\nfloat {name} = 1.0;\nvoid main() {{ gl_FragColor = vec4({name}); }}\n"
        );
        ok(&src, ShaderStage::Fragment, GlApi::WebGl1);
    }
    let leading_double =
        "precision highp float;\nfloat __foo = 1.0;\nvoid main() { gl_FragColor = vec4(__foo); }\n";
    let e = err(leading_double, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("reserved"), "{e}");
    let long = "a".repeat(257);
    let src = format!(
        "precision highp float;\nfloat {long};\nvoid main() {{ gl_FragColor = vec4(1.0); }}\n"
    );
    let e = err(&src, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("longer than 256"), "{e}");
    let define = format!("#define {} 1\nvoid main() {{}}\n", "M".repeat(257));
    let e = err(&define, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("longer than 256"), "{e}");
    let limit = "a".repeat(256);
    let ok_src = format!(
        "precision highp float;\nfloat {limit};\nvoid main() {{ gl_FragColor = vec4(1.0); }}\n"
    );
    ok(&ok_src, ShaderStage::Fragment, GlApi::WebGl1);
    for bad in [
        "precision highp float;\nvoid gl_fn(){}\nvoid main(){ gl_FragColor = vec4(1.0); }",
        "precision highp float;\nvoid f(float _webgl_param){}\nvoid main(){ gl_FragColor = vec4(1.0); }",
        "precision highp float;\nstruct S { float webgl_field; };\nvoid main(){ gl_FragColor = vec4(1.0); }",
        "precision highp float;\nvoid main(){ float input = 1.0; gl_FragColor = vec4(input); }",
    ] {
        let e = err(bad, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("reserved"), "{e}");
    }
}

#[test]
fn logical_and_or_short_circuit_side_effects_while_pure_rhs_stays_branchless() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  float x1 = 0.0;
  bool a = false && (x1 = 1.0, true);
  float x2 = 0.0;
  bool b = true || (x2 = 2.0, false);
  float x3 = 0.0;
  bool c = true && (x3 = 3.0, true);
  float x4 = 0.0;
  bool d = false || (x4 = 4.0, true);
  fragColor = vec4(
    x1 + (a ? 100.0 : 0.0),
    x2 + (b ? 100.0 : 0.0),
    x3 + (c ? 100.0 : 0.0),
    x4 + (d ? 100.0 : 0.0));
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(
        raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })),
        "side-effecting operands lower to a guarded branch"
    );
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 0.0, "false && rhs skipped");
    assert_eq!(
        out[0][1].to_array()[0],
        100.0,
        "true || rhs skipped, result true"
    );
    assert_eq!(out[0][2].to_array()[0], 103.0, "true && rhs runs");
    assert_eq!(out[0][3].to_array()[0], 104.0, "false || rhs runs");

    let pure = r#"#version 300 es
precision highp float;
uniform float u_a;
uniform float u_b;
out vec4 fragColor;
void main() {
  bool p = (u_a > 0.0) && (u_b > 0.0);
  fragColor = vec4(p ? 1.0 : 0.0, 0.0, 0.0, 1.0);
}
"#;
    let raw = ok(pure, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(
        !raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })),
        "pure rhs stays branchless"
    );
    for expr in ["1 && true", "true || 1", "bvec2(true) && bvec2(true)"] {
        let src = format!(
            "#version 300 es\nprecision highp float;\nout vec4 fragColor;\nvoid main() {{ bool v = {expr}; fragColor = vec4(v ? 1.0 : 0.0); }}\n"
        );
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("scalar bool"), "{expr}: {e}");
    }
}

#[test]
fn essl1_extension_directives_gate_builtins_and_macros() {
    let all = ShaderExtensions::all();
    let compile = |src: &str, api: GlApi, supported: ShaderExtensions| {
        compile_stage_with_extensions(src, ShaderStage::Fragment, api, supported)
    };

    let deriv =
        "precision mediump float;\nvoid main(){ float x = dFdx(1.0); gl_FragColor = vec4(x); }\n";
    let err = compile(deriv, GlApi::WebGl1, all).expect_err("dFdx needs the directive");
    assert!(err.contains("GL_OES_standard_derivatives"), "{err}");
    let enabled = format!("#extension GL_OES_standard_derivatives : enable\n{deriv}");
    compile(&enabled, GlApi::WebGl1, all).expect("enabled derivative compiles");
    let err = compile(&enabled, GlApi::WebGl1, ShaderExtensions::default())
        .expect_err("an unsupported enable is ignored");
    assert!(err.contains("GL_OES_standard_derivatives"), "{err}");
    let required = format!("#extension GL_OES_standard_derivatives : require\n{deriv}");
    let err = compile(&required, GlApi::WebGl1, ShaderExtensions::default())
        .expect_err("an unsupported require fails");
    assert!(err.contains("not supported"), "{err}");
    let late = "precision mediump float;\nvoid main(){\n#extension GL_OES_standard_derivatives : enable\n float x = dFdx(1.0); gl_FragColor = vec4(x); }\n";
    compile(late, GlApi::WebGl1, all).expect("a late enable compiles from its line on");

    let frag_depth = "precision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); gl_FragDepthEXT = 1.0; }\n";
    let err =
        compile(frag_depth, GlApi::WebGl1, all).expect_err("gl_FragDepthEXT needs the directive");
    assert!(err.contains("GL_EXT_frag_depth"), "{err}");
    let frag_depth_ext = format!("#extension GL_EXT_frag_depth : enable\n{frag_depth}");
    let fs = compile(&frag_depth_ext, GlApi::WebGl1, all).expect("enabled frag depth compiles");
    assert!(fs.reflection.writes_frag_depth);
    let bare_depth =
        "precision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); gl_FragDepth = 1.0; }\n";
    let err = compile(bare_depth, GlApi::WebGl1, all).expect_err("bare gl_FragDepth is ES 3.00");
    assert!(err.contains("gl_FragDepth"), "{err}");

    let lod = "precision mediump float;\nuniform sampler2D u_tex;\nvarying vec2 v_uv;\nvoid main(){ gl_FragColor = texture2DLodEXT(u_tex, v_uv, 0.0); }\n";
    let err = compile(lod, GlApi::WebGl1, all).expect_err("texture2DLodEXT needs the directive");
    assert!(err.contains("GL_EXT_shader_texture_lod"), "{err}");
    let lod_ext = format!("#extension GL_EXT_shader_texture_lod : enable\n{lod}");
    compile(&lod_ext, GlApi::WebGl1, all).expect("enabled texture LOD compiles");
    let lod_es3 = "#version 300 es\nprecision highp float;\nuniform samplerCube u_env;\nin vec3 v_dir;\nout vec4 fragColor;\nvoid main(){ fragColor = textureCubeLodEXT(u_env, v_dir, 1.0); }\n";
    let err = compile(lod_es3, GlApi::WebGl2, all).expect_err("EXT texture LOD is ES 1.00 only");
    assert!(err.contains("GLSL ES 3.00"), "{err}");

    let frag_data0 = "precision mediump float;\nvoid main(){ gl_FragData[0] = vec4(1.0); }\n";
    compile(frag_data0, GlApi::WebGl1, all).expect("gl_FragData[0] is core ESSL 1.00");
    let frag_data1 = "precision mediump float;\nvoid main(){ gl_FragData[1] = vec4(1.0); }\n";
    let err =
        compile(frag_data1, GlApi::WebGl1, all).expect_err("gl_FragData[1] needs the directive");
    assert!(err.contains("GL_EXT_draw_buffers"), "{err}");
    let frag_data1_ext = format!("#extension GL_EXT_draw_buffers : enable\n{frag_data1}");
    let fs = compile(&frag_data1_ext, GlApi::WebGl1, all).expect("enabled MRT compiles");
    assert_eq!(fs.reflection.color_output_count, 2);
    let frag_data4 = "precision mediump float;\nvoid main(){ gl_FragData[4] = vec4(1.0); }\n";
    let frag_data4_ext = format!("#extension GL_EXT_draw_buffers : enable\n{frag_data4}");
    let err =
        compile(&frag_data4_ext, GlApi::WebGl1, all).expect_err("gl_FragData[4] is out of range");
    assert!(err.contains("out of range"), "{err}");

    let max_buffers_src =
        "precision mediump float;\nvoid main(){ gl_FragColor = vec4(float(gl_MaxDrawBuffers)); }\n";
    for (supported, want) in [(ShaderExtensions::default(), 1.0f32), (all, 4.0f32)] {
        let raw = compile(max_buffers_src, GlApi::WebGl1, supported)
            .expect("gl_MaxDrawBuffers shader compiles");
        let shader = optimize_and_verify(raw).expect("optimizes");
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &fragment_builtins(),
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(outputs[0][0].to_array()[0], want, "gl_MaxDrawBuffers");
    }
    let max_frag_data = "#extension GL_EXT_draw_buffers : require\nprecision mediump float;\nvoid main(){ gl_FragData[gl_MaxDrawBuffers] = vec4(0.0); }\n";
    assert!(
        compile(max_frag_data, GlApi::WebGl1, all).is_err(),
        "gl_FragData[gl_MaxDrawBuffers] must fail compilation"
    );

    let macro_src = "#ifdef GL_EXT_frag_depth\n#error extension macro defined\n#endif\nprecision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    preprocess_with_extensions(macro_src, 100, ShaderExtensions::default())
        .expect("the macro stays undefined without the extension");
    let err = preprocess_with_extensions(
        macro_src,
        100,
        ShaderExtensions {
            ext_frag_depth: true,
            ..ShaderExtensions::default()
        },
    )
    .expect_err("the macro is defined for a supported extension");
    assert!(err.contains("extension macro defined"), "{err}");
    let macro_value =
        "#if GL_EXT_frag_depth != 1\n#error wrong macro value\n#endif\nvoid main(){}\n";
    preprocess_with_extensions(
        macro_value,
        100,
        ShaderExtensions {
            ext_frag_depth: true,
            ..ShaderExtensions::default()
        },
    )
    .expect("the macro value is 1");
    let err = preprocess_with_extensions(macro_value, 100, ShaderExtensions::default())
        .expect_err("the macro is undefined when unsupported");
    assert!(
        err.contains("undefined") || err.contains("GL_EXT_frag_depth"),
        "{err}"
    );

    let disabled = format!(
        "#extension GL_EXT_frag_depth : enable\n#extension GL_EXT_frag_depth : disable\n{frag_depth}"
    );
    let err = compile(&disabled, GlApi::WebGl1, all).expect_err("disable turns the extension off");
    assert!(err.contains("GL_EXT_frag_depth"), "{err}");
    let all_disabled =
        format!("#extension GL_EXT_frag_depth : enable\n#extension all : disable\n{frag_depth}");
    let err = compile(&all_disabled, GlApi::WebGl1, all).expect_err("all : disable turns it off");
    assert!(err.contains("GL_EXT_frag_depth"), "{err}");
    let late_disable = "#extension GL_EXT_frag_depth : enable\nprecision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); gl_FragDepthEXT = 1.0;\n#extension GL_EXT_frag_depth : disable\n}\n";
    let err = compile(late_disable, GlApi::WebGl1, all).expect_err("a late disable is rejected");
    assert!(err.contains("before shader code"), "{err}");
    let late_all_disable = "#extension GL_EXT_frag_depth : enable\nprecision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); gl_FragDepthEXT = 1.0; }\n#extension all : disable\n";
    let err = compile(late_all_disable, GlApi::WebGl1, all)
        .expect_err("a late all : disable is rejected");
    assert!(err.contains("before shader code"), "{err}");

    for bad in [
        "#extension all : require\n",
        "#extension all : enable\n",
        "#extension unknown : require\n",
        "#extension GL_EXT_frag_depth : bogus\n",
        "#extension GL_EXT_frag_depth\n",
    ] {
        let src =
            format!("{bad}precision mediump float;\nvoid main(){{ gl_FragColor = vec4(1.0); }}\n");
        assert!(
            compile(&src, GlApi::WebGl1, all).is_err(),
            "directive must fail: {bad}"
        );
    }
}

#[test]
fn integer_and_narrow_fragment_color_outputs_compile_and_pad() {
    let ivec_src = r#"#version 300 es
precision highp float;
precision highp int;
uniform highp isampler2D u_tex;
in vec2 v_uv;
out ivec4 out_color;
void main() { out_color = texture(u_tex, v_uv); }
"#;
    ok(ivec_src, ShaderStage::Fragment, GlApi::WebGl2);
    let uvec_src = r#"#version 300 es
precision highp float;
precision highp int;
uniform highp usampler2D u_tex;
in vec2 v_uv;
out uvec4 out_color;
void main() { out_color = texture(u_tex, v_uv); }
"#;
    ok(uvec_src, ShaderStage::Fragment, GlApi::WebGl2);
    let narrow = r#"#version 300 es
precision highp float;
precision highp int;
out uvec2 out_uv;
void main() { out_uv = uvec2(1u, 2u); }
"#;
    ok(narrow, ShaderStage::Fragment, GlApi::WebGl2);
    let float_src = r#"#version 300 es
precision highp float;
out float out_r;
void main() { out_r = 0.25; }
"#;
    let out = run_fragment_uniforms(float_src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 0.25);
    for (c, chan) in out[0].iter().enumerate().skip(1) {
        assert_eq!(chan.to_array()[0], 0.0, "padded channel {c}");
    }
    for decl in ["out bvec4 out_color;", "out mat2 out_m;"] {
        let src = format!("#version 300 es\nprecision highp float;\n{decl}\nvoid main() {{}}\n");
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("fragment output"), "{e}");
    }
}

// -- Conformance wave: precision, gl_DepthRange, language gates, structs ---------------------

#[test]
fn precision_defaults_depend_on_stage_and_version() {
    let frag_vs_default = "precision highp float;\nattribute vec4 p;\nuniform int u_count;\nvoid main(){ gl_Position = p; }\n";
    ok(frag_vs_default, ShaderStage::Vertex, GlApi::WebGl1);

    let no_precision = "uniform vec4 u_color;\nvoid main(){ gl_FragColor = u_color; }\n";
    let e = err(no_precision, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision"), "{e}");
    ok(
        &format!("precision mediump float;\n{no_precision}"),
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );

    // Fragment int defaults to mediump and vertex int defaults to highp.
    ok(
        "precision mediump float;\nuniform int u_i;\nvoid main(){ gl_FragColor = vec4(float(u_i)); }\n",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    ok(
        "precision highp float;\nuniform int u_i;\nvoid main(){ gl_Position = vec4(float(u_i)); }\n",
        ShaderStage::Vertex,
        GlApi::WebGl1,
    );

    // ES 3.00 samplers other than 2D and cube have no default precision.
    for stage in [ShaderStage::Vertex, ShaderStage::Fragment] {
        for sampler in [
            "sampler3D",
            "sampler2DArray",
            "sampler2DShadow",
            "isampler2D",
        ] {
            let body = if stage == ShaderStage::Vertex {
                "void main(){ gl_Position = vec4(0.0); }"
            } else {
                "out vec4 c; void main(){ c = vec4(0.0); }"
            };
            let src = format!(
                "#version 300 es\nprecision highp float;\nuniform {sampler} u_s;\n{body}\n"
            );
            let e = err(&src, stage, GlApi::WebGl2);
            assert!(e.contains("precision"), "{sampler}: {e}");
            let with_precision = src.replace("uniform ", "uniform highp ");
            ok(&with_precision, stage, GlApi::WebGl2);
            let with_default = src.replace("uniform ", "precision highp sampler3D;\nuniform ");
            if sampler == "sampler3D" {
                ok(&with_default, stage, GlApi::WebGl2);
            }
        }
        let sampler2d = format!(
            "#version 300 es\nprecision highp float;\nuniform sampler2D u_s;\n{}\n",
            if stage == ShaderStage::Vertex {
                "void main(){ gl_Position = vec4(0.0); }"
            } else {
                "out vec4 c; void main(){ c = vec4(0.0); }"
            }
        );
        ok(&sampler2d, stage, GlApi::WebGl2);
    }

    // ESSL 1.00 fragment float has no default; explicit precision works.
    let explicit = "void main(){ mediump vec4 c = vec4(1.0); gl_FragColor = c; }\n";
    ok(explicit, ShaderStage::Fragment, GlApi::WebGl1);
    let implicit = "void main(){ vec4 c = vec4(1.0); gl_FragColor = c; }\n";
    let e = err(implicit, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision"), "{e}");
}

#[test]
fn precision_declarations_scope_and_validate_types() {
    let block_scoped = r#"void main(){
  {
    precision mediump float;
    vec4 c = vec4(1.0);
    gl_FragColor = c;
  }
}
"#;
    ok(block_scoped, ShaderStage::Fragment, GlApi::WebGl1);
    let leaked = r#"void main(){
  {
    precision mediump float;
  }
  vec4 c = vec4(1.0);
  gl_FragColor = c;
}
"#;
    let e = err(leaked, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision"), "{e}");

    for bad in [
        "precision mediump void;",
        "precision mediump bool;",
        "precision mediump vec2;",
        "precision mediump bvec2;",
        "precision mediump ivec2;",
        "precision mediump mat2;",
        "precision mediump uint;",
    ] {
        let src = format!("#version 300 es\nprecision highp float;\n{bad}\nout vec4 c;\nvoid main(){{ c = vec4(0.0); }}\n");
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("precision") || e.contains("type"), "{bad}: {e}");
    }
    for bad in [
        "precision mediump void;",
        "precision mediump vec2;",
        "precision mediump mat2;",
        "precision mediump bool;",
    ] {
        let src =
            format!("{bad}\nprecision highp float;\nvoid main(){{ gl_FragColor = vec4(1.0); }}\n");
        err(&src, ShaderStage::Fragment, GlApi::WebGl1);
    }
    let e = err(
        "precision mediump sampler3D;\nprecision highp float;\nvoid main(){ gl_FragColor = vec4(1.0); }\n",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
    assert!(e.contains("GLSL ES 3.00"), "{e}");
    ok(
        "precision mediump sampler2D;\nprecision highp float;\nuniform sampler2D s;\nvoid main(){ gl_FragColor = vec4(1.0); }\n",
        ShaderStage::Fragment,
        GlApi::WebGl1,
    );
}

#[test]
fn explicit_precision_is_rejected_on_booleans_and_structs() {
    for stage in [ShaderStage::Vertex, ShaderStage::Fragment] {
        for ty in ["bool", "bvec2", "bvec3", "bvec4"] {
            let body = format!("mediump {ty} v;\nvoid main(){{}}\n");
            let src = if stage == ShaderStage::Vertex {
                body
            } else {
                format!("precision mediump float;\n{body}")
            };
            let e = err(&src, stage, GlApi::WebGl1);
            assert!(e.contains("precision") || e.contains("bool"), "{ty}: {e}");
        }
        let struct_var =
            "precision mediump float;\nstruct S { float f; };\nvoid main(){ mediump S s; }\n";
        let e = err(struct_var, stage, GlApi::WebGl1);
        assert!(e.contains("precision") || e.contains("struct"), "{e}");
        let struct_field =
            "precision mediump float;\nstruct S { mediump bool b; };\nvoid main(){}\n";
        err(struct_field, stage, GlApi::WebGl1);
    }
    let param = "precision mediump float;\nvoid f(float x) {}\nvoid main(){ f(1.0); gl_FragColor = vec4(1.0); }\n";
    ok(param, ShaderStage::Fragment, GlApi::WebGl1);
    let no_default = "void f(vec4 x) {}\nvoid main(){ f(vec4(1.0)); gl_FragColor = vec4(1.0); }\n";
    let e = err(no_default, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision"), "{e}");
    let no_precision_return =
        "vec4 f() { return vec4(1.0); }\nvoid main(){ gl_FragColor = f(); }\n";
    let e = err(no_precision_return, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision"), "{e}");
    let bool_param = "precision mediump float;\nvoid f(mediump bool b) {}\nvoid main(){}\n";
    let e = err(bool_param, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("precision") || e.contains("bool"), "{e}");
}

#[test]
fn precision_mismatch_on_shared_uniforms_is_a_link_error() {
    let link = |vs: &str, fs: &str| {
        let v = ok(vs, ShaderStage::Vertex, GlApi::WebGl1);
        let f = ok(fs, ShaderStage::Fragment, GlApi::WebGl1);
        crate::shader::link::link_raw(v, f, &[])
    };
    let vs_float = "precision highp float;\nuniform vec4 foo;\nvoid main(){ gl_Position = foo; }\n";
    let fs_medium =
        "precision mediump float;\nuniform vec4 foo;\nvoid main(){ gl_FragColor = foo; }\n";
    let e = link(vs_float, fs_medium).expect_err("float uniform precision must match");
    assert!(e.contains("precision"), "{e}");
    let fs_high = "precision highp float;\nuniform vec4 foo;\nvoid main(){ gl_FragColor = foo; }\n";
    link(vs_float, fs_high).expect("matching float precision links");

    let vs_int = "precision highp float;\nuniform int foo;\nvoid main(){ gl_Position = vec4(float(foo)); }\n";
    let fs_int = "precision mediump float;\nuniform int foo;\nvoid main(){ gl_FragColor = vec4(float(foo)); }\n";
    let e = link(vs_int, fs_int).expect_err("int uniform default precision must match");
    assert!(e.contains("precision"), "{e}");

    let vs_struct = "precision highp float;\nstruct foo { vec4 bar; };\nuniform foo baz;\nvoid main(){ gl_Position = baz.bar; }\n";
    let fs_struct = "precision mediump float;\nstruct foo { vec4 bar; };\nuniform foo baz;\nvoid main(){ gl_FragColor = baz.bar; }\n";
    let e = link(vs_struct, fs_struct).expect_err("struct field precision must match");
    assert!(e.contains("precision"), "{e}");

    let vs_bool = "precision highp float;\nuniform bool flag;\nvoid main(){ if (flag) gl_Position = vec4(0.0); }\n";
    let fs_bool = "precision mediump float;\nuniform bool flag;\nvoid main(){ if (flag) gl_FragColor = vec4(0.0); }\n";
    link(vs_bool, fs_bool).expect("bool uniforms have no precision to mismatch");
}

#[test]
fn depth_range_is_reflected_as_active_uniforms_with_default_values() {
    use crate::gl::{constants, ContextConfig, GlContext, ParameterValue};
    let mut ctx = GlContext::new(ContextConfig {
        api: GlApi::WebGl1,
        ..ContextConfig::default()
    })
    .expect("context");
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, "attribute vec4 p;\nvoid main(){ gl_Position = p; }\n");
    assert!(ctx.compile_shader(vs), "{}", ctx.get_shader_info_log(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(
        fs,
        "precision mediump float;\nvoid main(){ gl_FragColor = vec4(gl_DepthRange.near, gl_DepthRange.far, gl_DepthRange.diff, 1.0); }\n",
    );
    assert!(ctx.compile_shader(fs), "{}", ctx.get_shader_info_log(fs));
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
    let names: Vec<String> = ctx
        .active_uniforms(prog)
        .into_iter()
        .map(|(name, _, _)| name)
        .collect();
    for field in [
        "gl_DepthRange.near",
        "gl_DepthRange.far",
        "gl_DepthRange.diff",
    ] {
        assert!(names.iter().any(|name| name == field), "{field}: {names:?}");
        assert!(ctx.get_uniform_location(prog, field) >= 0, "{field}");
    }
    let near = ctx.get_uniform_location(prog, "gl_DepthRange.near");
    let far = ctx.get_uniform_location(prog, "gl_DepthRange.far");
    let diff = ctx.get_uniform_location(prog, "gl_DepthRange.diff");
    assert_eq!(
        ctx.get_uniform(prog, near),
        Some(ParameterValue::Float(0.0))
    );
    assert_eq!(ctx.get_uniform(prog, far), Some(ParameterValue::Float(1.0)));
    assert_eq!(
        ctx.get_uniform(prog, diff),
        Some(ParameterValue::Float(1.0))
    );
    ctx.depth_range(0.25, 0.75);
    ctx.use_program(prog);
    assert_eq!(
        ctx.get_uniform(prog, near),
        Some(ParameterValue::Float(0.25))
    );
    assert_eq!(
        ctx.get_uniform(prog, far),
        Some(ParameterValue::Float(0.75))
    );
    assert_eq!(
        ctx.get_uniform(prog, diff),
        Some(ParameterValue::Float(0.5))
    );
}

#[test]
fn essl100_rejects_while_do_in_out_and_attribute_structs() {
    for src in [
        "precision mediump float;\nvoid main(){ int k = 0; while (k < 5) { k++; } gl_FragColor = vec4(float(k)); }\n",
        "precision mediump float;\nvoid main(){ int k = 0; do { k++; } while (k < 5); gl_FragColor = vec4(float(k)); }\n",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("GLSL ES 3.00"), "{e}");
    }
    for src in [
        "void main(){ int k = 0; while (k < 5) { k++; } gl_FragColor = vec4(float(k)); }\n",
        "void main(){ int k = 0; do { k++; } while (k < 5); gl_FragColor = vec4(float(k)); }\n",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("precision") || e.contains("GLSL ES 3.00"), "{e}");
    }
    let while_es3 = "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int k = 0; while (k < 5) { k++; } c = vec4(float(k)); }\n";
    ok(while_es3, ShaderStage::Fragment, GlApi::WebGl2);
    for (src, stage, api) in [
        (
            "precision highp float;\nin vec4 p;\nvoid main(){ gl_Position = p; }\n",
            ShaderStage::Vertex,
            GlApi::WebGl1,
        ),
        (
            "precision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }\n",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        ),
    ] {
        let e = err(src, stage, api);
        assert!(e.contains("GLSL ES 3.00"), "{e}");
    }
    let struct_attr = "struct UserType { attribute vec4 position; };\nattribute UserType userAttr;\nvoid main(){ gl_Position = userAttr.position; }\n";
    let e = err(struct_attr, ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("struct") || e.contains("attribute"), "{e}");
}

#[test]
fn essl300_rejects_frag_depth_ext_and_disallowed_block_layouts() {
    let e = err(
        "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); gl_FragDepthEXT = 0.5; }\n",
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(e.contains("gl_FragDepthEXT"), "{e}");
    for word in ["packed", "shared"] {
        let src = format!(
            "#version 300 es\nprecision mediump float;\nlayout({word}) uniform foo {{ vec4 bar; }};\nout vec4 c;\nvoid main(){{ c = bar; }}\n"
        );
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains(word), "{e}");
    }
    for header in [
        "layout(std140) uniform foo",
        "layout(std140, row_major) uniform foo",
        "uniform foo",
    ] {
        let src = format!(
            "#version 300 es\nprecision mediump float;\n{header} {{ vec4 bar; }};\nout vec4 c;\nvoid main(){{ c = bar; }}\n"
        );
        ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
    }
}

#[test]
fn empty_declarations_cover_global_block_and_switch_forms() {
    let global_empty =
        ";\n;\nprecision highp float;\n;;\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    ok(global_empty, ShaderStage::Fragment, GlApi::WebGl1);
    let block_empty =
        "precision highp float;\nvoid main(){ float; float, a = 0.0; gl_FragColor = vec4(a); }\n";
    ok(block_empty, ShaderStage::Fragment, GlApi::WebGl1);
    let struct_inline = "precision highp float;\nstruct S { float member; }, a;\nvoid main(){ a.member = 0.0; gl_FragColor = vec4(a.member); }\n";
    ok(struct_inline, ShaderStage::Fragment, GlApi::WebGl1);
    for src in [
        "precision highp float;\nstruct S { float; float a; };\nvoid main(){ gl_FragColor = vec4(1.0); }\n",
        "precision highp float;\nstruct S { float, a; float b; };\nvoid main(){ gl_FragColor = vec4(1.0); }\n",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("identifier") || e.contains("expected"), "{e}");
    }
    let switch_empty = "#version 300 es\nprecision highp float;\nout vec4 c;\nuniform int u;\nvoid main(){ switch (u) { case 0: int; } c = vec4(1.0); }\n";
    ok(switch_empty, ShaderStage::Fragment, GlApi::WebGl2);
    let switch_empty_block = "#version 300 es\nprecision highp float;\nout vec4 c;\nuniform int u;\nvoid main(){ switch (u) { case 0: {} } c = vec4(1.0); }\n";
    ok(switch_empty_block, ShaderStage::Fragment, GlApi::WebGl2);
    let switch_nested_case = "#version 300 es\nprecision highp float;\nout vec4 c;\nuniform int u;\nvoid main(){ switch (u) { case 1: { case 0: c = vec4(1.0); } } }\n";
    let e = err(switch_nested_case, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("case") || e.contains("identifier"), "{e}");
}

#[test]
fn cross_version_shader_pairs_fail_to_link() {
    let es3_vs =
        "#version 300 es\nprecision mediump float;\nin vec4 p;\nvoid main(){ gl_Position = p; }\n";
    let es1_fs = "precision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    let es1_vs = "precision mediump float;\nattribute vec4 p;\nvoid main(){ gl_Position = p; }\n";
    let es3_fs =
        "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }\n";
    let v3 = ok(es3_vs, ShaderStage::Vertex, GlApi::WebGl2);
    let f1 = ok(es1_fs, ShaderStage::Fragment, GlApi::WebGl2);
    let e = crate::shader::link::link_raw(v3, f1, &[]).expect_err("ES3 vertex + ES1 fragment");
    assert!(e.contains("version"), "{e}");
    let v1 = ok(es1_vs, ShaderStage::Vertex, GlApi::WebGl2);
    let f3 = ok(es3_fs, ShaderStage::Fragment, GlApi::WebGl2);
    let e = crate::shader::link::link_raw(v1, f3, &[]).expect_err("ES1 vertex + ES3 fragment");
    assert!(e.contains("version"), "{e}");
    let v3 = ok(es3_vs, ShaderStage::Vertex, GlApi::WebGl2);
    let f3 = ok(es3_fs, ShaderStage::Fragment, GlApi::WebGl2);
    crate::shader::link::link_raw(v3, f3, &[]).expect("same version links");
}

#[test]
fn struct_scoping_and_nesting_depth_are_enforced() {
    let vs = |body: &str| format!("precision highp float;\nattribute vec4 a_position;\n{body}");
    let two_scopes = r#"
void main() {
  gl_Position = a_position;
  {
    struct T { int v1; };
    T x;
    gl_Position.x += float(x.v1);
  }
  {
    struct T { float v2; };
    T x;
    gl_Position.x += x.v2;
  }
}
"#;
    ok(&vs(two_scopes), ShaderStage::Vertex, GlApi::WebGl1);
    let outer_then_inner = r#"
void main() {
  struct T { int v1; };
  T x;
  gl_Position = a_position + vec4(float(x.v1));
  {
    struct T { float v2; };
    T y;
    gl_Position.x += y.v2;
  }
}
"#;
    ok(&vs(outer_then_inner), ShaderStage::Vertex, GlApi::WebGl1);
    let duplicate = r#"
void main() {
  struct T { int v1; };
  T x;
  gl_Position = a_position + vec4(float(x.v1));
  struct T { float v2; };
  T y;
  gl_Position.x += y.v2;
}
"#;
    let e = err(&vs(duplicate), ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("already defined"), "{e}");
    let masked = r#"
struct T { float f; };
void main() {
  T a;
  gl_Position = a_position;
  struct T { float q; };
  gl_Position.x += a.f;
  T b;
  gl_Position.y += b.q;
}
"#;
    ok(&vs(masked), ShaderStage::Vertex, GlApi::WebGl1);

    let nest = |n: usize| -> String {
        let mut src = String::from("precision highp float;\nstruct S0 { vec4 f; };\n");
        for i in 1..=n {
            src.push_str(&format!("struct S{i} {{ S{} inner; }};\n", i - 1));
        }
        let access = ".inner".repeat(n);
        src.push_str(&format!(
            "uniform S{n} u;\nvoid main(){{ gl_Position = u{access}.f; }}\n"
        ));
        src
    };
    let four = nest(3);
    ok(&four, ShaderStage::Vertex, GlApi::WebGl1);
    let five = nest(4);
    let e = err(&five, ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("nesting") || e.contains("exceeds"), "{e}");
}

#[test]
fn struct_arrays_reject_unary_equality_assignment_and_ternary() {
    for op in ["+", "-", "!", "~", "++", "--"] {
        let src = format!(
            "precision mediump float;\nstruct S {{ float t; }};\nvoid main(){{ S a; a.t = 1.0; S b = {op}a; gl_FragColor = vec4(b.t); }}\n"
        );
        let e = err(&src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(!e.is_empty(), "{op}");
    }
    let ok_struct_ops = "precision mediump float;\nstruct S { float t; };\nvoid main(){ S a; a.t = 1.0; S b = a; gl_FragColor = vec4(b.t); }\n";
    ok(ok_struct_ops, ShaderStage::Fragment, GlApi::WebGl1);

    let array_struct_eq = "precision mediump float;\nstruct S { float f[3]; };\nvoid main(){ S a; S b; if (a == b) { gl_FragColor = vec4(1.0); } }\n";
    let e = err(array_struct_eq, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("compar") || e.contains("cannot"), "{e}");
    let nested_array_eq = "precision mediump float;\nstruct S { float f[3]; };\nstruct T { S s; };\nvoid main(){ T a; T b; if (a != b) { gl_FragColor = vec4(1.0); } }\n";
    err(nested_array_eq, ShaderStage::Fragment, GlApi::WebGl1);
    let plain_struct_eq = "precision mediump float;\nstruct S { vec3 v; };\nvoid main(){ S a; S b; if (a == b) { gl_FragColor = vec4(1.0); } }\n";
    ok(plain_struct_eq, ShaderStage::Fragment, GlApi::WebGl1);

    let assign_array_struct = "precision mediump float;\nstruct S { float f[3]; };\nvoid main(){ S a; S b; a.f[0] = 0.0; b.f[0] = 1.0; a = b; gl_FragColor = vec4(a.f[0]); }\n";
    let e = err(assign_array_struct, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("struct") || e.contains("array"), "{e}");
    let assign_es3 = "#version 300 es\nprecision highp float;\nstruct S { float f[3]; };\nout vec4 c;\nvoid main(){ S a; S b; a.f[0] = 0.0; b.f[0] = 1.0; a = b; c = vec4(a.f[0]); }\n";
    ok(assign_es3, ShaderStage::Fragment, GlApi::WebGl2);

    let ternary_array = "precision mediump float;\nvoid main(){ float a[3]; float b[3]; float c[3] = true ? a : b; gl_FragColor = vec4(c[0]); }\n";
    let e = err(ternary_array, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("?:") || e.contains("cannot"), "{e}");
    let ternary_struct_array = "precision mediump float;\nstruct S { bool a[3]; };\nvoid main(){ S b; S c; S d = true ? b : c; gl_FragColor = vec4(1.0); }\n";
    err(ternary_struct_array, ShaderStage::Fragment, GlApi::WebGl1);
    let ternary_plain = "precision mediump float;\nvoid main(){ vec2 a = vec2(1.0); vec2 b = vec2(2.0); vec2 c = true ? a : b; gl_FragColor = vec4(c, 0.0, 1.0); }\n";
    ok(ternary_plain, ShaderStage::Fragment, GlApi::WebGl1);
}

#[test]
fn constructors_and_matrix_compound_assignment_follow_spec_rules() {
    let void_ctor = "precision mediump float;\nvoid foo() {}\nvoid main(){ gl_FragColor = vec4(0.0, foo(), 0.0, 0.0); }\n";
    let e = err(void_ctor, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("void") || e.contains("constructor"), "{e}");
    let void_stmt = "precision mediump float;\nvoid foo() {}\nvoid main(){ foo(); gl_FragColor = vec4(1.0); }\n";
    ok(void_stmt, ShaderStage::Fragment, GlApi::WebGl1);

    let sampler_ctor = "precision mediump float;\nuniform sampler2D s;\nvoid main(){ gl_FragColor = vec4(0.0, s, 0.0, 0.0); }\n";
    let e = err(sampler_ctor, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("unknown") || e.contains("sampler"), "{e}");

    let matrix_args = "precision mediump float;\nvoid main(){ mat2 m = mat2(1.0, mat2(1.0)); gl_FragColor = vec4(m[0].x); }\n";
    let e = err(matrix_args, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("matrix") || e.contains("constructor"), "{e}");
    let single_matrix = "precision mediump float;\nvoid main(){ mat3 m3 = mat3(1.0); mat2 m2 = mat2(m3); gl_FragColor = vec4(m2[0].x); }\n";
    ok(single_matrix, ShaderStage::Fragment, GlApi::WebGl1);
    let diag = "precision mediump float;\nvoid main(){ mat2 m = mat2(2.0); gl_FragColor = vec4(m[0].x); }\n";
    ok(diag, ShaderStage::Fragment, GlApi::WebGl1);

    let bad_compound = "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ mat2x3 m = mat2x3(1.0); m *= m; c = vec4(m[0].x); }\n";
    let e = err(bad_compound, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("multiply") || e.contains("mismatched"), "{e}");
    let good_compounds = r#"#version 300 es
precision highp float;
out vec4 c;
void main(){
  mat2x3 m = mat2x3(1.0);
  m *= mat2(1.0);
  m *= 2.0;
  m += m;
  vec3 v = vec3(1.0);
  v *= mat3(1.0);
  v *= 2.0;
  c = vec4(v, m[0].x);
}
"#;
    ok(good_compounds, ShaderStage::Fragment, GlApi::WebGl2);
    for src in [
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ float a = 1.0; vec2 b = vec2(1.0); a += b; c = vec4(a); }\n",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ vec2 a = vec2(1.0); vec3 b = vec3(1.0); a += b; c = vec4(a, 0.0, 1.0); }\n",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("cannot convert") || e.contains("mismatched"), "{e}");
    }
}

#[test]
fn fragment_output_arrays_write_consecutive_locations_and_reflect() {
    let src = r#"#version 300 es
precision highp float;
layout(location = 1) out highp vec4 out0[3];
void main(){
  out0[0] = vec4(1.0, 2.0, 3.0, 4.0);
  out0[1] = vec4(5.0, 6.0, 7.0, 8.0);
  out0[2] = vec4(9.0, 10.0, 11.0, 12.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(raw.reflection.color_output_count, 4);
    let out = raw
        .reflection
        .color_outputs
        .iter()
        .find(|out| out.name == "out0")
        .expect("out0 reflection");
    assert_eq!(out.location, 1);
    assert_eq!(out.array_len, 3);
    assert!(out.is_array);
    assert_eq!(out.ty, GlType::Vec4);

    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    // Location 0 is untouched; locations 1..=3 hold the three elements.
    assert_eq!(outputs[0][0].to_array()[0], 0.0);
    let expected = [
        [1.0, 2.0, 3.0, 4.0],
        [5.0, 6.0, 7.0, 8.0],
        [9.0, 10.0, 11.0, 12.0],
    ];
    for (k, want) in expected.into_iter().enumerate() {
        for (channel, value) in want.into_iter().enumerate() {
            assert_eq!(
                outputs[1 + k][channel].to_array()[0],
                value,
                "out0[{k}].{}",
                ["x", "y", "z", "w"][channel]
            );
        }
    }
}

#[test]
fn fragment_output_array_indexing_and_default_location() {
    let dynamic = r#"#version 300 es
precision highp float;
uniform int u_idx;
out highp vec4 out0[3];
void main(){
  int i = u_idx;
  out0[i] = vec4(7.0, 8.0, 9.0, 10.0);
}
"#;
    let raw = ok(dynamic, ShaderStage::Fragment, GlApi::WebGl2);
    let out = raw
        .reflection
        .color_outputs
        .iter()
        .find(|out| out.name == "out0")
        .expect("out0 reflection");
    assert_eq!(out.location, 0, "a lone output defaults to location 0");
    assert_eq!(out.array_len, 3);
    let idx = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_idx")
        .expect("u_idx")
        .offset as usize;
    let mut uniforms = vec![0.0; raw.reflection.uniform_f32_count as usize];
    uniforms[idx] = 1.0;
    let outputs = run_fragment_uniforms(dynamic, GlApi::WebGl2, &uniforms, &NullSampler);
    assert_eq!(outputs[1][0].to_array()[0], 7.0);
    assert_eq!(outputs[1][3].to_array()[0], 10.0);

    let narrow = r#"#version 300 es
precision highp float;
layout(location = 0) out mediump ivec2 out1[2];
void main(){ out1[0] = ivec2(3, 4); out1[1] = ivec2(5, 6); }
"#;
    let outputs = run_fragment_uniforms(narrow, GlApi::WebGl2, &[], &NullSampler);
    let bits = |slot: usize, channel: usize| outputs[slot][channel].to_array()[0].to_bits();
    assert_eq!(bits(0, 0), 3);
    assert_eq!(bits(0, 1), 4);
    assert_eq!(bits(0, 2), 0, "narrow outputs pad");
    assert_eq!(bits(1, 0), 5);
    assert_eq!(bits(1, 1), 6);

    let unsigned = r#"#version 300 es
precision highp float;
out highp uvec4 out0[4];
void main(){ out0[3] = uvec4(1u, 2u, 3u, 4u); }
"#;
    let raw = ok(unsigned, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(raw.reflection.color_output_count, 4);
    let out = &raw.reflection.color_outputs[0];
    assert_eq!(out.location, 0);
    assert_eq!(out.array_len, 4);
}

#[test]
fn fragment_output_array_validation_rejects_overlaps_and_oversize() {
    let oversize = r#"#version 300 es
precision highp float;
layout(location = 2) out vec4 out0[3];
void main(){ out0[0] = vec4(1.0); }
"#;
    let e = err(oversize, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("exceeding") || e.contains("location"), "{e}");

    let overlap = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a[2];
layout(location = 1) out vec4 b;
void main(){ a[0] = vec4(1.0); b = vec4(2.0); }
"#;
    let e = err(overlap, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("share location"), "{e}");

    let two_unlocated = r#"#version 300 es
precision highp float;
out vec4 a;
out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
    let e = err(two_unlocated, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("explicit layout(location"), "{e}");

    let first_unlocated = r#"#version 300 es
precision highp float;
out vec4 a;
layout(location = 1) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
    let e = err(first_unlocated, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("explicit layout(location"), "{e}");

    let unsized_array = r#"#version 300 es
precision highp float;
out vec4 out0[];
void main(){ out0[0] = vec4(1.0); }
"#;
    let e = err(unsized_array, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("size"), "{e}");
}

#[test]
fn uniform_block_instance_arrays_reflect_and_index() {
    let src = r#"#version 300 es
precision highp float;
layout(std140) uniform Block { float a; vec4 b; } inst[2];
uniform int u_idx;
out vec4 fragColor;
void main(){
  fragColor = vec4(inst[0].a + inst[1].a, inst[0].b.x, inst[u_idx].b.y, 1.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let a: Vec<_> = raw
        .reflection
        .uniforms
        .iter()
        .filter(|u| u.name == "Block.a")
        .collect();
    let b: Vec<_> = raw
        .reflection
        .uniforms
        .iter()
        .filter(|u| u.name == "Block.b")
        .collect();
    assert_eq!(a.len(), 2, "one active uniform per block instance");
    assert_eq!(b.len(), 2);
    assert_eq!(a[0].block_name.as_deref(), Some("Block[0]"));
    assert_eq!(a[1].block_name.as_deref(), Some("Block[1]"));
    assert_eq!(b[0].block_name.as_deref(), Some("Block[0]"));
    assert_eq!(b[1].block_name.as_deref(), Some("Block[1]"));
    assert_eq!(a[0].offset, 0);
    assert_eq!(b[0].offset, 4);
    assert_eq!(a[1].offset, 8, "second instance starts on a vec4 boundary");
    assert_eq!(b[1].offset, 12);
    assert_eq!(
        a[0].block_data_size, 32,
        "padded std140 block size in bytes"
    );
    assert_eq!(a[1].block_data_size, 32);
    assert!(a[0].is_std140 && a[1].is_std140);
    assert!(a[0].matrix_stride == 0 && !a[0].is_row_major);

    let idx_offset = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_idx")
        .expect("u_idx")
        .offset as usize;
    let mut uniforms = vec![0.0; raw.reflection.uniform_f32_count as usize];
    uniforms[a[0].offset as usize] = 1.0;
    uniforms[b[0].offset as usize] = 2.0;
    uniforms[a[1].offset as usize] = 10.0;
    uniforms[b[1].offset as usize + 1] = 30.0;
    uniforms[idx_offset] = 1.0;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &uniforms, &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 11.0);
    assert_eq!(outputs[0][1].to_array()[0], 2.0);
    assert_eq!(outputs[0][2].to_array()[0], 30.0);

    let loop_src = r#"#version 300 es
precision highp float;
layout(std140) uniform Block { float a; } inst[3];
out vec4 fragColor;
void main(){
  float sum = 0.0;
  for (int i = 0; i < 3; i++) sum += inst[i].a;
  fragColor = vec4(sum, 0.0, 0.0, 1.0);
}
"#;
    let raw = ok(loop_src, ShaderStage::Fragment, GlApi::WebGl2);
    let mut uniforms = vec![0.0; raw.reflection.uniform_f32_count as usize];
    for (instance, value) in [1.0f32, 2.0, 4.0].into_iter().enumerate() {
        let u = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| u.block_name.as_deref() == Some(&format!("Block[{instance}]")))
            .expect("block instance");
        uniforms[u.offset as usize] = value;
    }
    assert_eq!(
        run_fragment_uniforms(loop_src, GlApi::WebGl2, &uniforms, &NullSampler)[0][0].to_array()[0],
        7.0
    );
}

#[test]
fn std140_matrix_stride_and_row_major_load() {
    let src = r#"#version 300 es
precision highp float;
layout(std140, row_major) uniform B { mat4x3 m; } b;
out vec4 fragColor;
void main(){
  // Row-major: row 1 is (0, 0, 0, 1), so column 3 row 1 is 1 and row 2 is all zero.
  fragColor = vec4(b.m[0][0], b.m[3][1], b.m[3][2], b.m[3][0]);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let u = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "B.m")
        .expect("B.m");
    assert_eq!(u.ty, GlType::Mat4x3);
    assert_eq!(u.matrix_stride, 16);
    assert!(u.is_row_major);
    assert_eq!(u.block_data_size, 48, "3 vec4 rows = 48 bytes");
    let mut uniforms = vec![0.0; raw.reflection.uniform_f32_count as usize];
    // Row-major storage: row r at r * 4.
    uniforms[u.offset as usize + 4] = 0.0;
    uniforms[u.offset as usize + 4 + 3] = 1.0;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &uniforms, &NullSampler);
    assert_eq!(outputs[0][0].to_array()[0], 0.0);
    assert_eq!(outputs[0][1].to_array()[0], 1.0);
    assert_eq!(outputs[0][2].to_array()[0], 0.0);
    assert_eq!(outputs[0][3].to_array()[0], 0.0);

    let mixed = r#"#version 300 es
precision highp float;
layout(std140) uniform B {
  mat4x3 m;
  layout(row_major) mat2 n;
} b;
out vec4 fragColor;
void main(){ fragColor = vec4(b.m[0][0], b.n[1][0], 0.0, 1.0); }
"#;
    let raw = ok(mixed, ShaderStage::Fragment, GlApi::WebGl2);
    let m = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "B.m")
        .expect("B.m");
    let n = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "B.n")
        .expect("B.n");
    assert_eq!(m.offset, 0);
    assert_eq!(m.matrix_stride, 16);
    assert!(!m.is_row_major, "column-major by default");
    assert_eq!(n.offset, 16, "mat4x3 column-major takes 4 vec4 columns");
    assert_eq!(n.matrix_stride, 16);
    assert!(n.is_row_major);
    assert_eq!(
        n.block_data_size, 96,
        "16 + 8 slots rounded to vec4 = 96 bytes"
    );
}

#[test]
fn row_major_matrix_arrays_dynamic_indexing_compiles_and_reads() {
    let src = r#"#version 300 es
precision highp float;
uniform Stuff {
  layout(row_major) mat4 u_mat[3];
  layout(row_major) mat4 u_ndx[3];
} stuff;
out vec4 fragColor;
void main(){
  vec4 row = stuff.u_mat[int(stuff.u_ndx[1][1][3])][2];
  fragColor = row;
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let u_mat = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "Stuff.u_mat")
        .expect("Stuff.u_mat");
    let u_ndx = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "Stuff.u_ndx")
        .expect("Stuff.u_ndx");
    assert_eq!(u_mat.array_len, 3);
    assert_eq!(u_mat.array_stride, 16, "mat4 array stride in f32 slots");
    assert_eq!(u_mat.matrix_stride, 16);
    assert!(u_mat.is_row_major);
    assert_eq!(u_ndx.offset, u_mat.offset + 48);
    assert_eq!(u_ndx.block_data_size, 384);
    let mut uniforms = vec![0.0; raw.reflection.uniform_f32_count as usize];
    let base = u_mat.offset as usize;
    let mat_data: [[f32; 16]; 3] = [
        [
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
        ],
        [
            1.0, 5.0, 9.0, 13.0, 2.0, 6.0, 10.0, 14.0, 3.0, 7.0, 11.0, 15.0, 4.0, 8.0, 12.0, 16.0,
        ],
        [
            2.0, 10.0, 18.0, 22.0, 4.0, 12.0, 20.0, 28.0, 6.0, 14.0, 22.0, 30.0, 8.0, 16.0, 24.0,
            32.0,
        ],
    ];
    for (i, data) in mat_data.iter().enumerate() {
        uniforms[base + i * 16..base + (i + 1) * 16].copy_from_slice(data);
    }
    // u_ndx[1] row 3 col 1 = 1, selecting u_mat[1].
    let ndx_base = u_ndx.offset as usize;
    uniforms[ndx_base + 16 + 3 * 4 + 1] = 1.0;
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &uniforms, &NullSampler);
    for (channel, want) in [9.0, 10.0, 11.0, 12.0].into_iter().enumerate() {
        assert_eq!(outputs[0][channel].to_array()[0], want);
    }
}

#[test]
fn misplaced_version_directive_and_backslash_comments() {
    let newline =
        "\n#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }\n";
    let e = err(newline, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("first line"), "{e}");

    let comment = "// leading comment\n#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }\n";
    let e = err(comment, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("first line"), "{e}");

    let spaced = " \t#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ c = vec4(1.0); }\n";
    ok(spaced, ShaderStage::Fragment, GlApi::WebGl2);

    let backslash = r#"// vertex shader that uses backlash character in comments should succeed
// This is a li\ne wi\th backlash \\ characters \
in comments

void main()
{
    gl_Position = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
    ok(backslash, ShaderStage::Vertex, GlApi::WebGl1);
    ok(backslash, ShaderStage::Vertex, GlApi::WebGl2);
}

#[test]
fn long_identifiers_respect_the_es3_1024_limit() {
    let ident = format!("a{}", "1".repeat(1023));
    assert_eq!(ident.len(), 1024);
    let ok_src = format!(
        "#version 300 es\nprecision mediump float;\nuniform float {ident};\nout vec4 fragColor;\nvoid main(){{ fragColor = vec4({ident}, 0.0, 0.0, 1.0); }}\n"
    );
    ok(&ok_src, ShaderStage::Fragment, GlApi::WebGl2);

    let too_long = format!("a{}", "1".repeat(1024));
    assert_eq!(too_long.len(), 1025);
    let err_src = format!(
        "#version 300 es\nprecision mediump float;\nuniform float {too_long};\nout vec4 fragColor;\nvoid main(){{ fragColor = vec4({too_long}, 0.0, 0.0, 1.0); }}\n"
    );
    let e = err(&err_src, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("1024") || e.contains("longer"), "{e}");
}

#[test]
fn texture_offset_arguments_must_be_in_range_constants() {
    let non_constant = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_uv;
out vec4 c;
void main(){ ivec2 offset = ivec2(0); c = textureOffset(u_tex, u_uv, offset); }
"#;
    let e = err(non_constant, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("constant"), "{e}");

    let dynamic = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_uv;
uniform int x;
out vec4 c;
void main(){ c = textureOffset(u_tex, u_uv, ivec2(0, x)); }
"#;
    let e = err(dynamic, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("constant"), "{e}");

    let below = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_uv;
out vec4 c;
void main(){ c = textureOffset(u_tex, u_uv, ivec2(0, -9)); }
"#;
    let e = err(below, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("outside") || e.contains("range"), "{e}");

    let above = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_uv;
out vec4 c;
void main(){ c = texelFetchOffset(u_tex, ivec2(u_uv), 0, ivec2(8, 0)); }
"#;
    let e = err(above, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("outside") || e.contains("range"), "{e}");

    let valid = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec2 u_uv;
uniform float u_lod;
uniform vec2 u_dx;
uniform vec2 u_dy;
out vec4 c;
void main(){
  c = textureOffset(u_tex, u_uv, ivec2(-8, 7))
    + textureLodOffset(u_tex, u_uv, u_lod, ivec2(0, -1))
    + textureGradOffset(u_tex, u_uv, u_dx, u_dy, ivec2(1, 0))
    + texelFetchOffset(u_tex, ivec2(1), 0, ivec2(-1, 1));
}
"#;
    ok(valid, ShaderStage::Fragment, GlApi::WebGl2);

    let proj_non_constant = r#"#version 300 es
precision mediump float;
uniform sampler2D u_tex;
uniform vec4 u_uv;
out vec4 c;
void main(){ ivec2 offset = ivec2(0); c = textureProjOffset(u_tex, u_uv, offset); }
"#;
    let e = err(proj_non_constant, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("constant"), "{e}");
}

fn compile_and_link(
    vs_src: &str,
    fs_src: &str,
) -> Result<crate::shader::link::LinkedProgram, String> {
    let vs = compile(vs_src, ShaderStage::Vertex, GlApi::WebGl2)?;
    let fs = compile(fs_src, ShaderStage::Fragment, GlApi::WebGl2)?;
    crate::shader::link::link_raw(vs, fs, &[])
}

#[test]
fn uniform_block_member_names_follow_gles_rules() {
    let unnamed = r#"#version 300 es
precision highp float;
uniform UBOData { float UBORed; float UBOGreen; float UBOBlue; };
out vec4 fragColor;
void main(){ fragColor = vec4(UBORed, UBOGreen, UBOBlue, 1.0); }
"#;
    let raw = ok(unnamed, ShaderStage::Fragment, GlApi::WebGl2);
    let names: Vec<&str> = raw
        .reflection
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(names, ["UBORed", "UBOGreen", "UBOBlue"]);
    for u in &raw.reflection.uniforms {
        assert_eq!(u.block_name.as_deref(), Some("UBOData"));
        assert!(u.is_std140);
    }
    let offsets: Vec<u16> = raw.reflection.uniforms.iter().map(|u| u.offset).collect();
    assert_eq!(offsets, [0, 1, 2]);

    let unnamed_struct = r#"#version 300 es
precision highp float;
struct color_t { float red; float green; };
uniform UBOData { color_t color; color_t colors[2]; };
out vec4 fragColor;
void main(){ fragColor = vec4(color.red, colors[0].green, colors[1].red, 1.0); }
"#;
    let raw = ok(unnamed_struct, ShaderStage::Fragment, GlApi::WebGl2);
    let names: Vec<&str> = raw
        .reflection
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    for want in [
        "color.red",
        "color.green",
        "colors[0].red",
        "colors[0].green",
        "colors[1].red",
        "colors[1].green",
    ] {
        assert!(names.contains(&want), "missing {want}: {names:?}");
    }

    let named = r#"#version 300 es
precision highp float;
uniform UBOData { float Red; float Green; float Blue; } UBOA;
out vec4 fragColor;
void main(){ fragColor = vec4(UBOA.Red, UBOA.Green, UBOA.Blue, 1.0); }
"#;
    let raw = ok(named, ShaderStage::Fragment, GlApi::WebGl2);
    let names: Vec<&str> = raw
        .reflection
        .uniforms
        .iter()
        .map(|u| u.name.as_str())
        .collect();
    assert_eq!(names, ["UBOData.Red", "UBOData.Green", "UBOData.Blue"]);
    assert!(raw
        .reflection
        .uniforms
        .iter()
        .all(|u| u.block_name.as_deref() == Some("UBOData")));

    let array = r#"#version 300 es
precision highp float;
uniform UBOData { float Red; float Green; } UBOA[2];
out vec4 fragColor;
void main(){
  fragColor = vec4(UBOA[0].Red, UBOA[0].Green, UBOA[1].Red, UBOA[1].Green);
}
"#;
    let raw = ok(array, ShaderStage::Fragment, GlApi::WebGl2);
    let entries: Vec<(&str, Option<&str>)> = raw
        .reflection
        .uniforms
        .iter()
        .map(|u| (u.name.as_str(), u.block_name.as_deref()))
        .collect();
    assert_eq!(
        entries,
        [
            ("UBOData.Red", Some("UBOData[0]")),
            ("UBOData.Green", Some("UBOData[0]")),
            ("UBOData.Red", Some("UBOData[1]")),
            ("UBOData.Green", Some("UBOData[1]")),
        ]
    );
    assert!(entries.iter().all(|(name, _)| !name.starts_with("UBOA.")));

    let unsigned = r#"#version 300 es
precision highp float;
layout(std140) uniform U { uint id; uvec2 pair; } u;
out vec4 fragColor;
void main(){ fragColor = vec4(float(u.id), float(u.pair.x), 0.0, 1.0); }
"#;
    let raw = ok(unsigned, ShaderStage::Fragment, GlApi::WebGl2);
    let uniform = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(uniform("U.id").ty, GlType::UInt);
    assert_eq!(uniform("U.pair").ty, GlType::UVec2);
    assert_eq!(uniform("U.pair").offset, 2);
}

#[test]
fn uniform_block_names_are_not_identifiers() {
    let make_vsrc = |src: &str| {
        let src = if src.is_empty() { "void f() { }" } else { src };
        format!(
            "#version 300 es\nin vec4 vPosition;\n{src}\nvoid main() {{ f(); gl_Position = vPosition; }}\n"
        )
    };
    let make_fsrc = |src: &str| {
        let src = if src.is_empty() { "void f() { }" } else { src };
        format!("#version 300 es\nprecision mediump float;\n{src}\nvoid main() {{ f(); }}\n")
    };
    let cases = [
        (true, "uniform BlockName { vec4 member; };\nvoid f() { member; }"),
        (false, "uniform BlockName { vec4 member; };\nvoid f() { BlockName; }"),
        (
            false,
            "uniform BlockName { vec4 member; };\nvoid f() { BlockName.member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; };\nvoid f() { BlockName[0]; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; };\nvoid f() { BlockName[0].member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName;\nvoid f() { member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName;\nvoid f() { InstanceName; }",
        ),
        (
            true,
            "uniform BlockName { vec4 member; } InstanceName;\nvoid f() { InstanceName.member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName;\nvoid f() { InstanceName[0]; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName;\nvoid f() { InstanceName[0].member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName[1];\nvoid f() { member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName[1];\nvoid f() { InstanceName; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName[1];\nvoid f() { InstanceName.member; }",
        ),
        (
            false,
            "uniform BlockName { vec4 member; } InstanceName[1];\nvoid f() { InstanceName[0]; }",
        ),
        (
            true,
            "uniform BlockName { vec4 member; } InstanceName[1];\nvoid f() { InstanceName[0].member; }",
        ),
    ];
    let empty_vs = make_vsrc("");
    let empty_fs = make_fsrc("");
    for (expect_ok, src) in cases {
        let vs = make_vsrc(src);
        assert_eq!(
            compile_and_link(&vs, &empty_fs).is_ok(),
            expect_ok,
            "vertex shader: {src}"
        );
        let fs = make_fsrc(src);
        assert_eq!(
            compile_and_link(&empty_vs, &fs).is_ok(),
            expect_ok,
            "fragment shader: {src}"
        );
    }

    let no_output = ok(&empty_fs, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(no_output.reflection.color_outputs.is_empty());
}

#[test]
fn unsigned_types_keep_their_reflection_and_precision() {
    let vs_src = r#"#version 300 es
precision highp float;
in highp uint a_id;
in lowp uvec2 a_uv;
in int a_signed;
flat out highp uint v_id;
flat out lowp uvec2 v_uv;
flat out int v_signed;
void main(){
  v_id = a_id;
  v_uv = a_uv;
  v_signed = a_signed;
  gl_Position = vec4(0.0);
}
"#;
    let fs_src = r#"#version 300 es
precision highp float;
precision highp int;
flat in highp uint v_id;
flat in lowp uvec2 v_uv;
flat in int v_signed;
uniform highp uint u_id;
uniform highp uvec3 u_vec;
uniform highp int u_signed;
out highp uvec2 out_uv;
void main(){
  out_uv = v_uv + uvec2(v_id) + u_vec.xy + uvec2(u_signed) + uvec2(u_id);
  if (u_id == 0u && v_signed < 0) out_uv = uvec2(0u);
}
"#;
    let vs = ok(vs_src, ShaderStage::Vertex, GlApi::WebGl2);
    assert_eq!(vs.reflection.attributes[0].ty, GlType::UInt);
    assert_eq!(vs.reflection.attributes[1].ty, GlType::UVec2);
    assert_eq!(vs.reflection.attributes[2].ty, GlType::Int);
    assert_eq!(vs.reflection.varyings[0].ty, GlType::UInt);
    assert_eq!(vs.reflection.varyings[1].ty, GlType::UVec2);
    assert_eq!(vs.reflection.varyings[2].ty, GlType::Int);

    let fs = ok(fs_src, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(fs.reflection.varyings[0].ty, GlType::UInt);
    assert_eq!(fs.reflection.varyings[1].ty, GlType::UVec2);
    assert_eq!(fs.reflection.varyings[2].ty, GlType::Int);
    let uniform = |name: &str| {
        fs.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(uniform("u_id").ty, GlType::UInt);
    assert_eq!(uniform("u_vec").ty, GlType::UVec3);
    assert_eq!(uniform("u_signed").ty, GlType::Int);
    assert_eq!(fs.reflection.color_outputs[0].ty, GlType::UVec2);

    let struct_unsigned = r#"#version 300 es
precision highp float;
struct Bits { uint id; uvec4 mask; int delta; };
uniform Bits u;
out vec4 fragColor;
void main(){ fragColor = vec4(float(u.id), float(u.mask.x), float(u.delta), 1.0); }
"#;
    let raw = ok(struct_unsigned, ShaderStage::Fragment, GlApi::WebGl2);
    let uniform = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert_eq!(uniform("u.id").ty, GlType::UInt);
    assert_eq!(uniform("u.mask").ty, GlType::UVec4);
    assert_eq!(uniform("u.delta").ty, GlType::Int);

    for prec in ["lowp", "mediump", "highp"] {
        for (ty, expected) in [
            ("uint", GlType::UInt),
            ("uvec2", GlType::UVec2),
            ("uvec3", GlType::UVec3),
            ("uvec4", GlType::UVec4),
        ] {
            let vs = format!(
                "#version 300 es\nprecision highp float;\nflat out {prec} {ty} v;\nvoid main(){{ v = {ty}(0); gl_Position = vec4(0.0); }}\n"
            );
            let raw = ok(&vs, ShaderStage::Vertex, GlApi::WebGl2);
            assert_eq!(raw.reflection.varyings[0].ty, expected);
            let fs = format!(
                "#version 300 es\nprecision mediump float;\nflat in {prec} {ty} v;\nout {prec} {ty} o;\nvoid main(){{ o = v; }}\n"
            );
            let raw = ok(&fs, ShaderStage::Fragment, GlApi::WebGl2);
            assert_eq!(raw.reflection.color_outputs[0].ty, expected);
        }
    }
}

#[test]
fn fragment_output_and_varying_unsigned_type_linking() {
    let inherited = "#version 300 es\nprecision highp float;\nprecision lowp int;\nflat in uint v;\nout vec4 c;\nvoid main(){ c = vec4(float(v)); }\n";
    ok(inherited, ShaderStage::Fragment, GlApi::WebGl2);

    let bad_precision = "#version 300 es\nprecision mediump float;\nprecision mediump uint;\nout vec4 c;\nvoid main(){ c = vec4(0.0); }\n";
    let e = err(bad_precision, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("precision") || e.contains("type"), "{e}");

    let vs = "#version 300 es\nprecision highp float;\nflat out uint v;\nvoid main(){ v = 0u; gl_Position = vec4(0.0); }\n";
    let fs = "#version 300 es\nprecision highp float;\nflat in int v;\nout vec4 c;\nvoid main(){ c = vec4(float(v)); }\n";
    let e = compile_and_link(vs, fs).expect_err("uint and int varyings must not link");
    assert!(e.contains("varying") && e.contains('v'), "{e}");

    let fs_uint = "#version 300 es\nprecision highp float;\nflat in uint v;\nout vec4 c;\nvoid main(){ c = vec4(float(v)); }\n";
    compile_and_link(vs, fs_uint).expect("matching uint varyings link");
}

#[test]
fn transform_feedback_array_element_matrices_compile() {
    for (mat_ty, col_ty, cols) in [
        ("mat3x2", "vec2", 3usize),
        ("mat3", "vec3", 3),
        ("mat3x4", "vec4", 3),
    ] {
        let mut attrs = String::new();
        let mut body = String::new();
        for (v, elements) in [("v_varA", 3usize), ("v_varB", 4)] {
            for e in 0..elements {
                for c in 0..cols {
                    let attr = format!("a_{}_e{}_c{}", &v[2..], e, c);
                    attrs.push_str(&format!("in mediump {col_ty} {attr};\n"));
                    body.push_str(&format!("\t{v}[{e}][{c}] = {attr};\n"));
                }
            }
        }
        let vs_src = format!(
            "#version 300 es\nin highp vec4 a_position;\n{attrs}flat out mediump {mat_ty} v_varA[3];\nflat out mediump {mat_ty} v_varB[4];\nvoid main (void)\n {{\n\tgl_Position = a_position;\n{body}}}\n"
        );
        let add = match col_ty {
            "vec2" => "vec2(v_varA[0][0]).xxyy",
            "vec3" => "vec3(v_varA[0][0]).xyzx",
            _ => "vec4(v_varA[0][0])",
        };
        let add2 = match col_ty {
            "vec2" => "vec2(v_varB[0][0]).xxyy",
            "vec3" => "vec3(v_varB[0][0]).xyzx",
            _ => "vec4(v_varB[0][0])",
        };
        let fs_src = format!(
            "#version 300 es\nlayout(location = 0) out mediump vec4 o_color;\nuniform highp vec4 u_scale;\nuniform highp vec4 u_bias;\nflat in mediump {mat_ty} v_varA[3];\nflat in mediump {mat_ty} v_varB[4];\n\nvoid main (void)\n {{\n\thighp vec4 res = vec4(0.0);\n\tres += {add};\n\tres += {add2};\n\to_color = res * u_scale + u_bias;\n}}\n"
        );
        let vs = ok(&vs_src, ShaderStage::Vertex, GlApi::WebGl2);
        let fs = ok(&fs_src, ShaderStage::Fragment, GlApi::WebGl2);
        let e = crate::shader::link::link_raw(vs, fs, &[])
            .expect_err("22 active attributes exceed the link-time limit");
        assert!(
            e.contains("attribute") && e.contains("location"),
            "{mat_ty}: {e}"
        );
    }

    let vs = r#"#version 300 es
precision highp float;
in vec4 a_position;
flat out mediump mat3x2 m[2];
void main(){
  m[0][0] = vec2(1.0);
  m[0][1] = vec2(2.0);
  m[0][2] = vec2(3.0);
  m[1] = m[0];
  gl_Position = a_position;
}
"#;
    let fs = r#"#version 300 es
precision mediump float;
flat in mediump mat3x2 m[2];
out vec4 c;
void main(){ c = vec4(m[0][0], m[1][1]); }
"#;
    compile_and_link(vs, fs).expect("a matrix array within attribute limits links");
}

#[test]
fn struct_sampler_fields_declare_reflect_and_sample() {
    let src = r#"#version 300 es
precision mediump float;
struct S {
  mediump sampler2D m0;
  mediump samplerCube m1;
  mediump sampler2D m2[2];
};
uniform S u;
uniform S pair[2];
out vec4 fragColor;
void main(){
  fragColor = texture(u.m0, vec2(0.0)) + texture(u.m1, vec3(0.0))
            + texture(u.m2[1], vec2(0.0)) + texture(pair[1].m0, vec2(0.0));
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    assert_eq!(raw.reflection.sampler_count, 12);
    let uniform = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    let m0 = uniform("u.m0");
    assert_eq!(m0.ty, GlType::Sampler2D);
    assert_eq!(m0.sampler_slot, Some(0));
    assert_eq!(m0.precision, Some(Precision::Mediump));
    let m1 = uniform("u.m1");
    assert_eq!(m1.ty, GlType::SamplerCube);
    assert_eq!(m1.sampler_slot, Some(1));
    let m2 = uniform("u.m2");
    assert_eq!(m2.ty, GlType::Sampler2D);
    assert_eq!(m2.sampler_slot, Some(2));
    assert_eq!(m2.array_len, 2);
    assert!(m2.is_array);
    let pair = uniform("pair[1].m0");
    assert_eq!(pair.ty, GlType::Sampler2D);
    assert_eq!(pair.sampler_slot, Some(8));

    let samplers = RecordingSampler::new((1.0, 1.0));
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &samplers);
    let mut slots = samplers.slots.borrow().clone();
    slots.sort_unstable();
    slots.dedup();
    assert_eq!(slots, [0, 3, 8]);
    let red = outputs[0][0].to_array()[0];
    assert!((red - 1.0).abs() < 1e-4, "{red}");

    let array_field = r#"#version 300 es
precision mediump float;
struct S { mediump sampler2D m[2]; };
uniform S u;
out vec4 fragColor;
void main(){ fragColor = texture(u.m[1], vec2(0.0)); }
"#;
    let raw = ok(array_field, ShaderStage::Fragment, GlApi::WebGl2);
    let m = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u.m")
        .expect("u.m");
    assert_eq!(m.ty, GlType::Sampler2D);
    assert_eq!(m.array_len, 2);
    assert!(m.is_array);
    assert_eq!(m.sampler_slot, Some(0));
}

#[test]
fn struct_assignment_and_equality_reject_sampler_members() {
    let ok_assign = "precision mediump float;\nstruct S { vec3 v; };\nvoid main(){ S a; S b; a.v = vec3(1.0); b.v = vec3(2.0); a = b; gl_FragColor = vec4(a.v, 1.0); }\n";
    ok(ok_assign, ShaderStage::Fragment, GlApi::WebGl1);
    let ok_eq = "precision mediump float;\nstruct S { vec3 v; };\nvoid main(){ S a; S b; a.v = vec3(1.0); b.v = vec3(1.0); if (a == b) gl_FragColor = vec4(1.0); }\n";
    ok(ok_eq, ShaderStage::Fragment, GlApi::WebGl1);

    for api in [GlApi::WebGl1, GlApi::WebGl2] {
        let version = if api == GlApi::WebGl2 {
            "#version 300 es\n"
        } else {
            ""
        };
        let assign = format!(
            "{version}precision mediump float;\nstruct S {{ sampler2D s; }};\nuniform S a;\n{}void main(){{ S b; b = a; {}}}\n",
            if api == GlApi::WebGl2 {
                "out vec4 c;\n"
            } else {
                ""
            },
            if api == GlApi::WebGl2 {
                "c = vec4(1.0);"
            } else {
                "gl_FragColor = vec4(1.0);"
            }
        );
        let e = err(&assign, ShaderStage::Fragment, api);
        assert!(e.contains("sampler"), "{api:?}: {e}");

        let nested = format!(
            "{version}precision mediump float;\nstruct S {{ sampler2D s[2]; }};\nstruct T {{ S inner; }};\nuniform T a;\n{}void main(){{ T b; if (a == b) {{}} }}\n",
            if api == GlApi::WebGl2 {
                "out vec4 c;\n"
            } else {
                ""
            }
        );
        let e = err(&nested, ShaderStage::Fragment, api);
        assert!(e.contains("sampler"), "{api:?}: {e}");
    }

    let array_assign = "precision mediump float;\nstruct S { float f[3]; };\nvoid main(){ S a; S b; a.f[0] = 0.0; b.f[0] = 1.0; a = b; gl_FragColor = vec4(a.f[0]); }\n";
    let e = err(array_assign, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("array") || e.contains("struct"), "{e}");
    let array_eq = "precision mediump float;\nstruct S { float f[3]; };\nvoid main(){ S a; S b; if (a != b) gl_FragColor = vec4(1.0); }\n";
    let e = err(array_eq, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("compar") || e.contains("cannot"), "{e}");
}

#[test]
fn sampler_struct_function_arguments_resolve_their_slots() {
    let single = r#"precision mediump float;
struct SomeStruct { sampler2D source; };
vec4 fun(SomeStruct s) { return texture2D(s.source, vec2(0.5)); }
uniform SomeStruct green;
void main() { gl_FragColor = fun(green); }
"#;
    let raw = ok(single, ShaderStage::Fragment, GlApi::WebGl1);
    assert_eq!(raw.reflection.uniforms[0].name, "green.source");
    assert_eq!(raw.reflection.uniforms[0].sampler_slot, Some(0));
    let samplers = RecordingSampler::new((1.0, 1.0));
    let (outputs, alive) = run_fragment(single, GlApi::WebGl1, &[], &samplers);
    assert!(alive.all_true());
    assert_eq!(*samplers.slots.borrow(), vec![0u8; 4]);
    for (c, want) in SAMPLE_COLOR.iter().enumerate() {
        assert!((outputs[0][c].to_array()[0] - want).abs() < 1e-6);
    }

    let struct_param_array = r#"precision mediump float;
struct SomeStruct { sampler2D source; };
vec4 fun(SomeStruct s[2]) { return texture2D(s[0].source, vec2(0.5)); }
uniform SomeStruct green[2];
void main() { gl_FragColor = fun(green); }
"#;
    let raw = ok(struct_param_array, ShaderStage::Fragment, GlApi::WebGl1);
    let slots: Vec<_> = raw
        .reflection
        .uniforms
        .iter()
        .map(|u| (u.name.as_str(), u.sampler_slot))
        .collect();
    assert_eq!(
        slots,
        vec![("green[0].source", Some(0)), ("green[1].source", Some(1))]
    );
    let samplers = RecordingSampler::new((1.0, 1.0));
    let (_, alive) = run_fragment(struct_param_array, GlApi::WebGl1, &[], &samplers);
    assert!(alive.all_true());
    assert_eq!(*samplers.slots.borrow(), vec![0u8; 4]);

    let array_in_struct = r#"precision mediump float;
struct S { sampler2D sam[2]; };
uniform S uni;
vec4 useSampler(S arg) { return texture2D(arg.sam[0], vec2(0.0, 0.0)); }
vec4 outer(S arg) { return useSampler(arg); }
void main() { gl_FragColor = vec4(outer(uni)); }
"#;
    let raw = ok(array_in_struct, ShaderStage::Fragment, GlApi::WebGl1);
    let uniform = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "uni.sam")
        .expect("uni.sam");
    assert_eq!(uniform.sampler_slot, Some(0));
    assert_eq!(uniform.array_len, 2);
    assert!(uniform.is_array);
    let samplers = RecordingSampler::new((1.0, 1.0));
    let (_, alive) = run_fragment(array_in_struct, GlApi::WebGl1, &[], &samplers);
    assert!(alive.all_true());
    assert_eq!(*samplers.slots.borrow(), vec![0u8; 4]);
}

#[test]
fn single_struct_array_instance_block_compare_shader_compiles() {
    let mut fragment = String::from(
        r#"#version 300 es
in mediump float v_vtxResult;
layout(location = 0) out mediump vec4 dEQP_FragColor;
struct S {
    highp ivec3 a;
    mediump mat3 b[4];
    highp vec4 c;
};
layout(std140) uniform Block {
    lowp uint u;
    S s[3];
    mediump vec4 v;
} block[3];
mediump float compare_float (highp float a, highp float b) { return abs(a - b) < 0.05 ? 1.0 : 0.0; }
mediump float compare_vec3 (highp vec3 a, highp vec3 b) { return compare_float(a.x, b.x)*compare_float(a.y, b.y)*compare_float(a.z, b.z); }
mediump float compare_vec4 (highp vec4 a, highp vec4 b) { return compare_float(a.x, b.x)*compare_float(a.y, b.y)*compare_float(a.z, b.z)*compare_float(a.w, b.w); }
mediump float compare_mat3 (highp mat3 a, highp mat3 b) { return compare_vec3(a[0], b[0])*compare_vec3(a[1], b[1])*compare_vec3(a[2], b[2]); }
mediump float compare_uint (highp uint a, highp uint b) { return a == b ? 1.0 : 0.0; }
void main (void) {
    mediump float result = 1.0;
"#,
    );
    for instance in 0..3 {
        fragment.push_str(&format!(
            "\tresult *= compare_uint(block[{instance}].u, 0u);\n"
        ));
        for element in 0..3 {
            for matrix in 0..4 {
                fragment.push_str(&format!(
                    "\tresult *= compare_mat3(block[{instance}].s[{element}].b[{matrix}], mat3(1.0));\n"
                ));
            }
            fragment.push_str(&format!(
                "\tresult *= compare_vec4(block[{instance}].s[{element}].c, vec4(0.0));\n"
            ));
        }
        fragment.push_str(&format!(
            "\tresult *= compare_vec4(block[{instance}].v, vec4(0.0));\n"
        ));
    }
    fragment.push_str("    dEQP_FragColor = vec4(1.0, v_vtxResult, result, 1.0);\n}\n");
    ok(&fragment, ShaderStage::Fragment, GlApi::WebGl2);

    let vertex = r#"#version 300 es
in highp vec4 a_position;
struct S {
    highp ivec3 a;
    mediump mat3 b[4];
    highp vec4 c;
};
layout(std140) uniform Block {
    lowp uint u;
    S s[3];
    mediump vec4 v;
} block[2];
void main() {
    vec4 value = vec4(block[1].s[2].b[3][1], block[0].s[0].c.x);
    gl_Position = a_position + value;
}
"#;
    ok(vertex, ShaderStage::Vertex, GlApi::WebGl2);
}

#[test]
fn uniform_block_struct_exceeding_255_scalars_compiles() {
    let fragment = r#"#version 300 es
precision highp float;
struct S {
    mat4 m;
    vec4 v[4];
};
layout(std140) uniform Block {
    S s[8];
    vec4 tail;
} b;
out vec4 color;
void main() { color = b.s[0].m[0] + b.s[7].v[3] + b.tail; }
"#;
    ok(fragment, ShaderStage::Fragment, GlApi::WebGl2);

    let vertex = r#"#version 300 es
precision highp float;
struct S {
    mat4 m;
    vec4 v[4];
};
layout(std140) uniform Block {
    S s[8];
    vec4 tail;
} b;
void main() { gl_Position = b.s[0].m[0] + b.s[7].v[3] + b.tail; }
"#;
    ok(vertex, ShaderStage::Vertex, GlApi::WebGl2);
}

#[test]
fn single_member_struct_constructor_and_inline_varying_structs_work() {
    let ctor = r#"#version 100
precision mediump float;
struct S { mat2 rotation; };
void main(void) { float angle = 1.0; S(mat2(1.0, angle, 1.0, 1.0)); }
"#;
    ok(ctor, ShaderStage::Fragment, GlApi::WebGl1);
    let bad_ctor = r#"#version 100
precision mediump float;
struct S { mat2 rotation; };
void main(void) { S(vec2(1.0)); gl_FragColor = vec4(1.0); }
"#;
    assert!(!err(bad_ctor, ShaderStage::Fragment, GlApi::WebGl1).is_empty());

    let vs = r#"#version 300 es
in vec4 vPosition;
flat out struct S { int field; } v_s;
void main() {
    v_s.field = 1;
    gl_Position = vPosition;
}
"#;
    let fs = r#"#version 300 es
precision highp float;
flat in struct S { int field; } v_s;
out vec4 my_FragColor;
void main() {
    my_FragColor = vec4(1 - v_s.field, v_s.field, 0, 1);
}
"#;
    let program = compile_and_link(vs, fs).expect("inline varying structs link");
    assert_eq!(program.varyings.len(), 1);
    assert_eq!(program.varyings[0].name, "v_s");
    assert!(program.varyings[0].flat);
    assert!(program
        .vs
        .ops
        .iter()
        .any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot >= crate::shader::ir::vert_out::VARYING_BASE)));
    assert!(program
        .fs
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoadInput { .. })));
}

#[test]
fn matrix_row_major_ubo_mat4_conversion_renders_green() {
    let src = r#"#version 300 es
precision mediump float;
out highp vec4 my_FragColor;
layout(std140, row_major) uniform b {
    mat4x3 m;
};
void main() {
    my_FragColor = mat4(m) * vec4(0.0, 0.0, 0.0, 1.0);
}
"#;
    let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    let uniform = &raw.reflection.uniforms[0];
    assert!(uniform.is_row_major);
    assert_eq!(uniform.matrix_stride, 16);
    assert_eq!(uniform.offset, 0);
    let uniforms = [
        0.0f32, 0.0, 0.0, 0.0, // row 0
        0.0, 0.0, 0.0, 1.0, // row 1
        0.0, 0.0, 0.0, 0.0, // row 2
    ];
    let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &uniforms, &NullSampler);
    let green = outputs[0].map(|lane| lane.to_array()[0]);
    assert_eq!(green, [0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn essl1_and_essl3_invariance_rules_compile_and_link() {
    let vs_var = "varying vec4 v_varying;\nvoid main(){ gl_Position = v_varying; }\n";
    let vs_inv =
        "varying vec4 v_varying;\ninvariant v_varying;\nvoid main(){ gl_Position = v_varying; }\n";
    let vs_qual = "invariant varying vec4 v_varying;\nvoid main(){ gl_Position = v_varying; }\n";
    let vs_global = "#pragma STDGL invariant(all)\nvarying vec4 v_varying;\nvoid main(){ gl_Position = v_varying; }\n";
    let fs_var = "precision mediump float;\nvarying vec4 v_varying;\nvoid main(){ gl_FragColor = v_varying; }\n";
    let fs_inv = "precision mediump float;\ninvariant varying vec4 v_varying;\nvoid main(){ gl_FragColor = v_varying; }\n";
    let fs_sep = "precision mediump float;\nvarying vec4 v_varying;\ninvariant v_varying;\nvoid main(){ gl_FragColor = v_varying; }\n";
    let fs_global = "#pragma STDGL invariant(all)\nprecision mediump float;\nvarying vec4 v_varying;\nvoid main(){ gl_FragColor = v_varying; }\n";

    let v_var = ok(vs_var, ShaderStage::Vertex, GlApi::WebGl1);
    let v_inv = ok(vs_inv, ShaderStage::Vertex, GlApi::WebGl1);
    let v_qual = ok(vs_qual, ShaderStage::Vertex, GlApi::WebGl1);
    let v_global = ok(vs_global, ShaderStage::Vertex, GlApi::WebGl1);
    let f_var = ok(fs_var, ShaderStage::Fragment, GlApi::WebGl1);
    let f_inv = ok(fs_inv, ShaderStage::Fragment, GlApi::WebGl1);
    let f_sep = ok(fs_sep, ShaderStage::Fragment, GlApi::WebGl1);
    let f_global = ok(fs_global, ShaderStage::Fragment, GlApi::WebGl1);

    let link = |vs: &RawShader, fs: &RawShader| {
        crate::shader::link::link_raw(vs.clone(), fs.clone(), &[]).map(|_| ())
    };
    assert!(link(&v_var, &f_inv).is_err());
    assert!(link(&v_inv, &f_var).is_err());
    assert!(link(&v_global, &f_var).is_err());
    assert!(link(&v_inv, &f_inv).is_ok());
    assert!(link(&v_qual, &f_inv).is_ok());
    assert!(link(&v_inv, &f_sep).is_ok());
    assert!(link(&v_var, &f_global).is_ok());
    assert!(link(&v_inv, &f_global).is_err());

    let wrong_order = "precision mediump float;\ninvariant v_varying;\nvarying vec4 v_varying;\nvoid main(){ gl_FragColor = v_varying; }\n";
    let e = err(wrong_order, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("invariant"), "{e}");

    let vs_position_var = "void main(){ gl_Position = vec4(0.0); }\n";
    let vs_position_inv = "invariant gl_Position;\nvoid main(){ gl_Position = vec4(0.0); }\n";
    let fs_coord_var = "precision mediump float;\nvoid main(){ gl_FragColor = gl_FragCoord; }\n";
    let fs_coord_inv =
        "precision mediump float;\ninvariant gl_FragCoord;\nvoid main(){ gl_FragColor = gl_FragCoord; }\n";
    let vp_var = ok(vs_position_var, ShaderStage::Vertex, GlApi::WebGl1);
    let vp_inv = ok(vs_position_inv, ShaderStage::Vertex, GlApi::WebGl1);
    let fc_var = ok(fs_coord_var, ShaderStage::Fragment, GlApi::WebGl1);
    let fc_inv = ok(fs_coord_inv, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(link(&vp_inv, &fc_inv).is_ok());
    assert!(link(&vp_var, &fc_inv).is_err());
    assert!(link(&vp_inv, &fc_var).is_ok());
    assert!(link(&vp_var, &fc_var).is_ok());

    let vs_point_var = "void main(){ gl_Position = vec4(0.0); gl_PointSize = 1.0; }\n";
    let vs_point_inv =
        "invariant gl_PointSize;\nvoid main(){ gl_Position = vec4(0.0); gl_PointSize = 1.0; }\n";
    let fs_point_var =
        "precision mediump float;\nvoid main(){ gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }\n";
    let fs_point_inv =
        "precision mediump float;\ninvariant gl_PointCoord;\nvoid main(){ gl_FragColor = vec4(gl_PointCoord, 0.0, 1.0); }\n";
    let vpt_var = ok(vs_point_var, ShaderStage::Vertex, GlApi::WebGl1);
    let vpt_inv = ok(vs_point_inv, ShaderStage::Vertex, GlApi::WebGl1);
    let fpc_var = ok(fs_point_var, ShaderStage::Fragment, GlApi::WebGl1);
    let fpc_inv = ok(fs_point_inv, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(link(&vpt_inv, &fpc_inv).is_ok());
    assert!(link(&vpt_var, &fpc_inv).is_err());
    assert!(link(&vpt_inv, &fpc_var).is_ok());

    let front_inv = "precision mediump float;\ninvariant gl_FrontFacing;\nvoid main(){ gl_FragColor = gl_FrontFacing ? vec4(1.0) : vec4(0.0); }\n";
    err(front_inv, ShaderStage::Fragment, GlApi::WebGl1);
    let frag_inv = "precision mediump float;\ninvariant gl_FragColor;\ninvariant gl_FragData;\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    ok(frag_inv, ShaderStage::Fragment, GlApi::WebGl1);

    let vs3_inv = "#version 300 es\nprecision mediump float;\ninvariant out vec4 v_varying;\nvoid main(){ v_varying = vec4(0.0); gl_Position = v_varying; }\n";
    let vs3_sep = "#version 300 es\nprecision mediump float;\nout vec4 v_varying;\ninvariant v_varying;\nvoid main(){ v_varying = vec4(0.0); gl_Position = v_varying; }\n";
    let vs3_global = "#version 300 es\nprecision mediump float;\n#pragma STDGL invariant(all)\nout vec4 v_varying;\nvoid main(){ v_varying = vec4(0.0); gl_Position = v_varying; }\n";
    let fs3_var = "#version 300 es\nprecision mediump float;\nin vec4 v_varying;\nout vec4 my_color;\nvoid main(){ my_color = v_varying; }\n";
    let fs3_in_inv = "#version 300 es\nprecision mediump float;\ninvariant in vec4 v_varying;\nout vec4 my_color;\nvoid main(){ my_color = v_varying; }\n";
    let fs3_global = "#version 300 es\n#pragma STDGL invariant(all)\nprecision mediump float;\nin vec4 v_varying;\nout vec4 my_color;\nvoid main(){ my_color = v_varying; }\n";
    let v3_inv = ok(vs3_inv, ShaderStage::Vertex, GlApi::WebGl2);
    let v3_sep = ok(vs3_sep, ShaderStage::Vertex, GlApi::WebGl2);
    let v3_global = ok(vs3_global, ShaderStage::Vertex, GlApi::WebGl2);
    let f3_var = ok(fs3_var, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(crate::shader::link::link_raw(v3_inv.clone(), f3_var.clone(), &[]).is_ok());
    assert!(crate::shader::link::link_raw(v3_sep, f3_var.clone(), &[]).is_ok());
    assert!(crate::shader::link::link_raw(v3_global, f3_var, &[]).is_ok());
    let e = err(fs3_in_inv, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("invariant"), "{e}");
    let e = err(fs3_global, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("invariant"), "{e}");

    // Invariance in an earlier compile must not affect a fresh shader.
    let fresh_var = ok(vs_var, ShaderStage::Vertex, GlApi::WebGl1);
    assert!(link(&fresh_var, &f_inv).is_err());
}

#[test]
fn essl3_array_and_struct_array_equality_compares_elements() {
    let int_arrays = r#"#version 300 es
precision mediump float;
out vec4 fragColor;
void main() {
    int a[3];
    int b[3];
    int c[3];
    for (int i = 0; i < 3; ++i) {
        a[i] = i;
        b[i] = i;
        c[i] = i + 1;
    }
    bool success = (a == b) && (a != c);
    fragColor = vec4(success ? 1.0 : 0.0, 0.0, 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(int_arrays, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 1.0);

    let struct_arrays = r#"#version 300 es
precision mediump float;
out vec4 fragColor;
struct S { int foo; };
void main() {
    S a[3];
    S b[3];
    S c[3];
    for (int i = 0; i < 3; ++i) {
        a[i].foo = i;
        b[i].foo = i;
        c[i].foo = i + 1;
    }
    bool success = (a == b) && (a != c);
    fragColor = vec4(success ? 1.0 : 0.0, 0.0, 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(struct_arrays, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 1.0);

    let bool_struct = r#"#version 300 es
precision mediump float;
out vec4 fragColor;
struct MyStruct { bool a[2]; };
void main() {
    MyStruct b;
    b.a[0] = true;
    b.a[1] = false;
    MyStruct c;
    c.a[0] = true;
    c.a[1] = false;
    MyStruct d;
    d.a[0] = true;
    d.a[1] = true;
    fragColor = vec4(b == c ? 1.0 : 0.0, b != d ? 1.0 : 0.0, 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(bool_struct, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 1.0, "equal bool arrays");
    assert_eq!(out[0][1].to_array()[0], 1.0, "different bool arrays");

    for src in [
        "#version 300 es\nprecision mediump float;\nuniform float a[3];\nuniform float b[3];\nout vec4 c;\nvoid main(){ c = vec4((a == b) ? 1.0 : 0.0); }\n",
        "#version 300 es\nprecision mediump float;\nuniform vec3 a[3];\nuniform vec3 b[3];\nout vec4 c;\nvoid main(){ c = vec4((a != b) ? 1.0 : 0.0); }\n",
        "#version 300 es\nprecision mediump float;\nuniform mat3 a[3];\nuniform mat3 b[3];\nout vec4 c;\nvoid main(){ c = vec4((a == b) ? 1.0 : 0.0); }\n",
    ] {
        ok(src, ShaderStage::Fragment, GlApi::WebGl2);
    }

    let es1_array = "precision mediump float;\nvoid main(){ float a[3]; float b[3]; if (a == b) { gl_FragColor = vec4(1.0); } }\n";
    let e = err(es1_array, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("compar") || e.contains("cannot"), "{e}");
}

#[test]
fn uniform_and_varying_packing_limits_follow_appendix_a7() {
    let link_es1 = |vs: &str, fs: &str| -> Result<(), String> {
        let v = compile(vs, ShaderStage::Vertex, GlApi::WebGl1)?;
        let f = compile(fs, ShaderStage::Fragment, GlApi::WebGl1)?;
        crate::shader::link::link_raw(v, f, &[]).map(|_| ())
    };
    let vs_base = "attribute vec4 a_position;\nvoid main(){ gl_Position = a_position; }\n";
    let fs_base = "precision mediump float;\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    let vs_vec4_array = |n: usize| {
        format!("attribute vec4 a_position;\nuniform vec4 u[{n}];\nvoid main(){{ gl_Position = a_position + u[0]; }}\n")
    };
    let fs_vec4_array = |n: usize| {
        format!("precision mediump float;\nuniform vec4 u[{n}];\nvoid main(){{ gl_FragColor = u[0]; }}\n")
    };
    assert!(link_es1(&vs_vec4_array(256), fs_base).is_ok());
    let e = link_es1(&vs_vec4_array(257), fs_base).expect_err("257 vertex uniform vectors");
    assert!(e.contains("uniform"), "{e}");
    assert!(link_es1(vs_base, &fs_vec4_array(224)).is_ok());
    let e = link_es1(vs_base, &fs_vec4_array(225)).expect_err("225 fragment uniform vectors");
    assert!(e.contains("uniform"), "{e}");

    let declare_uniforms = |prefix: &str, ty: &str, count: usize, suffix: &str| {
        let mut src = String::from(prefix);
        for i in 0..count {
            src.push_str(&format!("uniform {ty} u{i};\n"));
        }
        src.push_str(suffix);
        src
    };
    let vs_tail = "void main(){ gl_Position = vec4(0.0); }\n";
    let fs_tail = "void main(){ gl_FragColor = vec4(1.0); }\n";
    let vs_scalars_ok = declare_uniforms("attribute vec4 a_position;\n", "bool", 1024, vs_tail);
    assert!(link_es1(&vs_scalars_ok, fs_base).is_ok());
    let vs_scalars_bad = declare_uniforms("attribute vec4 a_position;\n", "bool", 1025, vs_tail);
    let e = link_es1(&vs_scalars_bad, fs_base).expect_err("1025 bool uniforms");
    assert!(e.contains("uniform"), "{e}");
    let fs_scalars_ok = declare_uniforms("precision mediump float;\n", "float", 896, fs_tail);
    assert!(link_es1(vs_base, &fs_scalars_ok).is_ok());
    let fs_scalars_bad = declare_uniforms("precision mediump float;\n", "float", 897, fs_tail);
    let e = link_es1(vs_base, &fs_scalars_bad).expect_err("897 float uniforms");
    assert!(e.contains("uniform"), "{e}");

    let fs_varying_vec3 = |n: usize| {
        format!("precision mediump float;\nvarying vec3 v[{n}];\nvoid main(){{ gl_FragColor = vec4(v[0], 1.0); }}\n")
    };
    let fs_mat2 = |n: usize| {
        format!("precision mediump float;\nvarying mat2 v[{n}];\nvoid main(){{ gl_FragColor = vec4(v[0][0][0], 0.0, 0.0, 1.0); }}\n")
    };
    let vs_mat2 = |n: usize| {
        format!("attribute vec4 a_position;\nvarying mat2 v[{n}];\nvoid main(){{ v[0] = mat2(1.0); gl_Position = a_position; }}\n")
    };
    let vs_vec3 = |n: usize| {
        format!("attribute vec4 a_position;\nvarying vec3 v[{n}];\nvoid main(){{ v[0] = vec3(1.0); gl_Position = a_position; }}\n")
    };
    link_es1(&vs_mat2(8), &fs_mat2(8)).expect("8 mat2 varyings");
    let e = link_es1(&vs_mat2(9), &fs_mat2(9)).expect_err("9 mat2 varyings");
    assert!(e.contains("varying"), "{e}");
    link_es1(&vs_vec3(16), &fs_varying_vec3(16)).expect("16 vec3 varyings");
    let e = link_es1(&vs_vec3(17), &fs_varying_vec3(17)).expect_err("17 vec3 varyings");
    assert!(e.contains("varying"), "{e}");

    let vs3 = "#version 300 es\nprecision highp float;\nlayout(location = 0) in vec4 a_position;\nvoid main(){ gl_Position = a_position; }\n";
    let fs3 = "#version 300 es\nprecision highp float;\nlayout(std140) uniform B { vec4 v[300]; } b;\nout vec4 fragColor;\nvoid main(){ fragColor = b.v[0]; }\n";
    compile_and_link(vs3, fs3).expect("uniform block members are excluded from default packing");
}

#[test]
fn preprocessor_identifiers_limits_comments_and_charset_are_enforced() {
    let vertex_main = "void main(){ gl_Position = vec4(0.0); }\n";
    for (api, prefix) in [(GlApi::WebGl1, ""), (GlApi::WebGl2, "#version 300 es\n")] {
        let bad = format!("{prefix}precision highp float;\nfloat __foo;\n{vertex_main}");
        let e = err(&bad, ShaderStage::Vertex, api);
        assert!(e.contains("reserved"), "{e}");
        let ok_src =
            format!("{prefix}precision highp float;\nfloat foo__bar = 1.0;\n{vertex_main}");
        ok(&ok_src, ShaderStage::Vertex, api);
    }
    let version_macro =
        "#version 300 es\n#if __VERSION__ == 300\nvoid main(){ gl_Position = vec4(0.0); }\n#endif\n";
    ok(version_macro, ShaderStage::Vertex, GlApi::WebGl2);
    let define_body = |prefix: &str, len: usize| {
        format!(
            "{prefix}#define LEN {}\nvoid main(){{ gl_Position = vec4(0.0); }}\n",
            "X".repeat(len)
        )
    };
    assert!(compile(&define_body("", 256), ShaderStage::Vertex, GlApi::WebGl1).is_ok());
    let e = err(&define_body("", 257), ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("256") || e.contains("longer"), "{e}");
    assert!(compile(
        &define_body("#version 300 es\n", 1024),
        ShaderStage::Vertex,
        GlApi::WebGl2
    )
    .is_ok());
    let e = err(
        &define_body("#version 300 es\n", 1025),
        ShaderStage::Vertex,
        GlApi::WebGl2,
    );
    assert!(e.contains("1024") || e.contains("longer"), "{e}");
    let long_ident = "a".repeat(1023);
    let ident_src = format!(
        "#version 300 es\nprecision highp float;\nuniform float _{long_ident};\nout vec4 c;\nvoid main(){{ c = vec4(_{long_ident}, 0.0, 0.0, 1.0); }}\n"
    );
    ok(&ident_src, ShaderStage::Fragment, GlApi::WebGl2);
    let ess1_ident_src = format!(
        "precision highp float;\nuniform float _{long_ident};\nvoid main(){{ gl_FragColor = vec4(_{long_ident}); }}\n"
    );
    ok(&ess1_ident_src, ShaderStage::Fragment, GlApi::WebGl2);
    let ess1_long = format!("a{}", "1".repeat(1024));
    let ess1_bad = format!(
        "precision highp float;\nuniform float {ess1_long};\nvoid main(){{ gl_FragColor = vec4({ess1_long}); }}\n"
    );
    let e = err(&ess1_bad, ShaderStage::Fragment, GlApi::WebGl2);
    assert!(e.contains("1024") || e.contains("longer"), "{e}");
    let ess1_define_lo = define_body("", 1024);
    ok(&ess1_define_lo, ShaderStage::Vertex, GlApi::WebGl2);
    let e = err(&define_body("", 1025), ShaderStage::Vertex, GlApi::WebGl2);
    assert!(e.contains("1024") || e.contains("longer"), "{e}");

    let pre = |src: &str| crate::shader::preprocess::preprocess(src, 100);
    assert!(pre("void main() {}/*").is_err());
    assert!(pre("void main() {}/**").is_err());
    assert!(pre("void main() {}/**/").is_ok());
    assert!(pre("void main() {}//").is_ok());
    assert!(pre("// \\\na\nvoid main() {}").is_ok());
    assert!(pre("/* non-ascii \u{4e00}\u{4e9b} */\nvoid main() {}").is_ok());
    assert!(pre("#if UNDEFINED_FOO\nvoid main() {}\n#else\nvoid main() {}\n#endif\n").is_err());
    assert!(pre("#if defined(UNDEFINED_FOO)\n#error no\n#else\nvoid main() {}\n#endif\n").is_ok());
    assert!(pre("#define TEST // $\n").is_ok());
    assert!(pre("#if 0\n$\n#endif\n").is_ok());
    assert!(pre("#if 0\n#$\n#endif\n").is_ok());
    assert!(pre("#define TEST $\n").is_err());
    assert!(pre("#$\n").is_err());
    assert!(pre("#\"\n").is_err());
    assert!(pre("#\u{4e00}\u{4e9b}\u{6ce8}\u{91ca}\n").is_err());
    assert!(pre("#line 42 \"foo.glsl\"\n").is_err());
    assert!(pre("##line 42 \"foo.glsl\"\n").is_err());
    let fast_line = "precision mediump float;\n#line 42 \"foo.glsl\"\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    err(fast_line, ShaderStage::Fragment, GlApi::WebGl1);
    let dollar = "precision mediump float;\n$\nvoid main(){ gl_FragColor = vec4(1.0); }\n";
    err(dollar, ShaderStage::Fragment, GlApi::WebGl1);
}

#[test]
fn global_initializers_and_loop_conditions_follow_webgl_rules() {
    for src in [
        "precision mediump float;\nconst float c = 1.0;\nfloat f = c;\nvoid main(){ gl_FragColor = vec4(f); }\n",
        "precision mediump float;\nfloat c = 1.0;\nfloat f = c;\nvoid main(){ gl_FragColor = vec4(f); }\n",
        "precision mediump float;\nuniform float u;\nfloat f = u;\nvoid main(){ gl_FragColor = vec4(f); }\n",
        "precision mediump float;\nfloat c = 1.0;\nfloat f = sin(c);\nvoid main(){ gl_FragColor = vec4(f); }\n",
        "precision mediump float;\nfloat green = 1.0;\nfloat black = 0.0;\nfloat f = true ? green : black;\nvoid main(){ gl_FragColor = vec4(0.0, f, 0.0, 1.0); }\n",
        "precision mediump float;\nuniform float u_zero;\nfloat green = 1.0 + u_zero;\nfloat f = true ? green : u_zero;\nvoid main(){ gl_FragColor = vec4(0.0, f, 0.0, 1.0); }\n",
        "precision mediump float;\nstruct S { float zero; int one; };\nuniform S us;\nS s = us;\nvoid main(){ gl_FragColor = vec4(float(s.one)); }\n",
        "precision mediump float;\nint i = gl_MaxFragmentUniformVectors;\nvoid main(){ gl_FragColor = vec4(float(i)); }\n",
    ] {
        ok(src, ShaderStage::Fragment, GlApi::WebGl1);
    }
    for (src, stage) in [
        (
            "precision mediump float;\nuniform sampler2D s;\nattribute vec4 aPosition;\nfloat f = texture2DLod(s, vec2(0.5, 0.5), 0.0).x;\nvoid main(){ gl_Position = aPosition; }\n",
            ShaderStage::Vertex,
        ),
        (
            "precision mediump float;\nattribute vec4 aPosition;\nfloat f = aPosition.x;\nvoid main(){ gl_Position = aPosition; }\n",
            ShaderStage::Vertex,
        ),
        (
            "precision mediump float;\nattribute vec4 aPosition;\nfloat foo(){ return 1.0; }\nfloat f = foo();\nvoid main(){ gl_Position = aPosition; }\n",
            ShaderStage::Vertex,
        ),
        (
            "precision mediump float;\nfloat c = 1.0;\nfloat f = (c = 0.0);\nvoid main(){ gl_FragColor = vec4(f); }\n",
            ShaderStage::Fragment,
        ),
        (
            "precision mediump float;\nfloat c = 1.0;\nfloat f = (c++);\nvoid main(){ gl_FragColor = vec4(f); }\n",
            ShaderStage::Fragment,
        ),
        (
            "precision mediump float;\nvec4 v = gl_FragCoord;\nvoid main(){ gl_FragColor = v; }\n",
            ShaderStage::Fragment,
        ),
    ] {
        let e = err(src, stage, GlApi::WebGl1);
        assert!(e.contains("initializer"), "{e}");
    }
    let varying_init =
        "precision mediump float;\nvarying float v;\nfloat f = v;\nvoid main(){ gl_FragColor = vec4(f); }\n";
    let e = err(varying_init, ShaderStage::Fragment, GlApi::WebGl1);
    assert!(e.contains("initializer"), "{e}");

    let for_ok = "precision highp float;\nattribute vec4 a_position;\nvoid main(){ for (int i = 0; i < 5 + 5; i++) { } gl_Position = a_position; }\n";
    ok(for_ok, ShaderStage::Vertex, GlApi::WebGl1);
    let for_const = "precision highp float;\nattribute vec4 a_position;\nvoid main(){ const int constVar = 5; for (int i = 0; i < 5 + constVar; i++) { } gl_Position = a_position; }\n";
    ok(for_const, ShaderStage::Vertex, GlApi::WebGl1);
    let for_nonconst = "precision highp float;\nattribute vec4 a_position;\nvoid main(){ int nonConstVar = 10; for (int i = 0; i < nonConstVar; i++) { } gl_Position = a_position; }\n";
    let e = err(for_nonconst, ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("loop") || e.contains("constant"), "{e}");
    let for_uniform = "precision highp float;\nuniform int u_numIterations;\nattribute vec4 a_position;\nvoid main(){ for (int i = 0; i < u_numIterations; i++) { } gl_Position = a_position; }\n";
    let e = err(for_uniform, ShaderStage::Vertex, GlApi::WebGl1);
    assert!(e.contains("loop") || e.contains("constant"), "{e}");
    let es3_dynamic = "#version 300 es\nprecision highp float;\nuniform int u_n;\nout vec4 c;\nvoid main(){ float acc = 0.0; for (int i = 0; i < u_n; i++) { acc += 1.0; } c = vec4(acc); }\n";
    ok(es3_dynamic, ShaderStage::Fragment, GlApi::WebGl2);
}

#[test]
fn es3_forbidden_operators_and_sequence_constants() {
    for src in [
        "#version 300 es\nprecision mediump float;\nvoid main(){ const float a = (0.0, 1.0); }\n",
        "#version 300 es\nprecision mediump float;\nvoid main(){ float a[(2, 3)]; }\n",
        "#version 300 es\nprecision mediump float;\nvoid main(){ float a[3]; float b[3] = (true, a); }\n",
        "#version 300 es\nprecision mediump float;\nstruct MyStruct { bool a[3]; };\nvoid main(){ MyStruct b; MyStruct c = (true, b); }\n",
        "#version 300 es\nprecision mediump float;\nvoid foo(){}\nvoid main(){ (foo(), foo()); }\n",
        "#version 300 es\nprecision mediump float;\nvoid foo(){}\nvoid main(){ true ? foo() : foo(); }\n",
    ] {
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(!e.is_empty(), "{e}");
    }
    let es1_seq_const = "precision mediump float;\nvoid main(){ const float a = (0.0, 1.0); float b[(2, 3)]; gl_FragColor = vec4(a + b[0]); }\n";
    ok(es1_seq_const, ShaderStage::Fragment, GlApi::WebGl1);
    let es3_seq_scalar = "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ float x = (0.0, 0.5); c = vec4(x, 0.0, 0.0, 1.0); }\n";
    let out = run_fragment_uniforms(es3_seq_scalar, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 0.5);
}

#[test]
fn bool_and_bvec2_uniform_shaders_compile_and_link() {
    let vs = r#"#version 300 es
in highp vec4 a_position;
out mediump float v_vtxOut;
uniform bvec2 u_vec;
mediump float compare_float (mediump float a, mediump float b) { return abs(a - b) < 0.05 ? 1.0 : 0.0; }
mediump float compare_bvec2 (bvec2 a, bvec2 b) { return a == b ? 1.0 : 0.0; }
void main (void) {
    gl_Position = a_position;
    v_vtxOut = 1.0;
    v_vtxOut *= compare_bvec2(u_vec, bvec2(false, false));
    v_vtxOut *= compare_bvec2(u_vec, bvec2(false, false));
}
"#;
    let fs = r#"#version 300 es
in mediump float v_vtxOut;
uniform bool u_var;
uniform bool u_array[2];
mediump float compare_bool (bool a, bool b) { return a == b ? 1.0 : 0.0; }
layout(location = 0) out mediump vec4 dEQP_FragColor;
void main (void) {
    mediump float result = v_vtxOut;
    result *= compare_bool(u_var, false);
    result *= compare_bool(u_array[1], false);
    dEQP_FragColor = vec4(result, result, result, 1.0);
}
"#;
    compile_and_link(vs, fs).expect("bool uniform shaders link");
}

#[test]
fn shader_validation_and_builtin_regressions() {
    let mut fails = Vec::new();
    macro_rules! check_fail {
        ($name:expr, $src:expr, $stage:expr, $api:expr $(,)?) => {
            if compile($src, $stage, $api).is_ok() {
                fails.push(format!("{}: compiled but should fail", $name));
            }
        };
    }
    macro_rules! check_ok {
        ($name:expr, $src:expr, $stage:expr, $api:expr $(,)?) => {
            if let Err(e) = compile($src, $stage, $api) {
                fails.push(format!("{}: failed: {e}", $name));
            }
        };
    }
    let v = ShaderStage::Vertex;
    let f = ShaderStage::Fragment;
    let g1 = GlApi::WebGl1;
    let g2 = GlApi::WebGl2;
    check_ok!(
        "while_pp",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int i = 0; while (i++ < 3); c = vec4(1.0); }\n",
        f, g2,
    );
    check_fail!(
        "const_uniform",
        "precision mediump float;\nuniform float u;\nvoid main(){ const float c = u; gl_FragColor = vec4(c); }\n",
        f, g1,
    );
    check_fail!(
        "const_variable",
        "precision mediump float;\nvoid main(){ float x = 1.0; const float c = x; gl_FragColor = vec4(c); }\n",
        f, g1,
    );
    check_fail!(
        "const_param",
        "precision mediump float;\nfloat func(const float p){ const float c = p; return c; }\nvoid main(){ gl_FragColor = vec4(func(1.0)); }\n",
        f, g1,
    );
    check_fail!(
        "const_func",
        "precision mediump float;\nfloat func(){ return 1.0; }\nvoid main(){ const float c = func(); gl_FragColor = vec4(c); }\n",
        f, g1,
    );
    check_ok!(
        "const_const",
        "precision mediump float;\nvoid main(){ const float a = 10.0; const float b = a; gl_FragColor = vec4(b); }\n",
        f, g1,
    );
    check_fail!(
        "qual_order",
        "precision mediump float;\nvoid main(){ mediump uniform float x; gl_FragColor = vec4(x); }\n",
        f, g1,
    );
    check_fail!(
        "invariant_attr",
        "invariant attribute mediump float val;\nvoid main(){ gl_Position = vec4(val); }\n",
        v,
        g1,
    );
    check_fail!(
        "invariant_uniform",
        "invariant uniform mediump float val;\nvoid main(){ gl_Position = vec4(val); }\n",
        v,
        g1,
    );
    check_fail!(
        "reserved_image",
        "#version 300 es\nprecision mediump float;\nout vec4 c;\nvoid main(){ float image1DShadow = 1.0; c = vec4(image1DShadow); }\n",
        f, g2,
    );
    check_fail!(
        "essl1_mod_eq",
        "precision mediump float;\nvoid main(){ int x = 3; x %= 2; gl_FragColor = vec4(float(x)); }\n",
        f, g1,
    );
    check_fail!(
        "essl1_shift_eq",
        "precision mediump float;\nvoid main(){ int x = 3; x <<= 2; gl_FragColor = vec4(float(x)); }\n",
        f, g1,
    );
    check_fail!(
        "essl1_bias_vs",
        "precision mediump float;\nuniform sampler2D s;\nvoid main(){ gl_Position = texture2D(s, vec2(0.0), 1.0); }\n",
        v, g1,
    );
    check_fail!(
        "essl1_lod_fs",
        "precision mediump float;\nuniform sampler2D s;\nvoid main(){ gl_FragColor = texture2DLod(s, vec2(0.0), 1.0); }\n",
        f, g1,
    );
    check_fail!(
        "shadow_offset",
        "#version 300 es\nprecision highp float;\nuniform sampler2DArrayShadow s;\nout vec4 c;\nvoid main(){ c = vec4(textureOffset(s, vec4(0.0), ivec2(1))); }\n",
        f, g2,
    );
    check_fail!(
        "switch_dup",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int x = 1; switch (x) { case 1: c = vec4(1.0); break; case 1: c = vec4(0.0); break; } }\n",
        f, g2,
    );
    check_fail!(
        "switch_dup_default",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int x = 1; switch (x) { default: c = vec4(1.0); break; default: c = vec4(0.0); break; } }\n",
        f, g2,
    );
    check_fail!(
        "switch_nonconst",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int x = 1; int y = 2; switch (x) { case y: c = vec4(1.0); break; } }\n",
        f, g2,
    );
    check_fail!(
        "switch_pre",
        "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ int x = 1; switch (x) { x = 2; case 1: c = vec4(1.0); break; } }\n",
        f, g2,
    );
    check_fail!(
        "varying_int_g1",
        "precision mediump float;\nvarying int v;\nvoid main(){ v = 1; gl_Position = vec4(0.0); }\n",
        v, g1,
    );
    check_fail!(
        "varying_bool_g1",
        "precision mediump float;\nvarying bool v;\nvoid main(){ v = true; gl_Position = vec4(0.0); }\n",
        v, g1,
    );
    check_fail!(
        "varying_int_g2_noflat",
        "#version 300 es\nprecision highp float;\nout int v;\nvoid main(){ v = 1; gl_Position = vec4(0.0); }\n",
        v, g2,
    );
    check_ok!(
        "varying_int_g2_flat",
        "#version 300 es\nprecision highp float;\nflat out int v;\nvoid main(){ v = 1; gl_Position = vec4(0.0); }\n",
        v, g2,
    );
    check_fail!(
        "varying_bool_g2",
        "#version 300 es\nprecision highp float;\nflat out bool v;\nvoid main(){ v = true; gl_Position = vec4(0.0); }\n",
        v, g2,
    );
    check_fail!(
        "varying_struct_array",
        "#version 300 es\nprecision highp float;\nstruct S { float a[3]; };\nout S v;\nvoid main(){ v.a[0] = 1.0; gl_Position = vec4(0.0); }\n",
        v, g2,
    );
    check_fail!(
        "sampler_loop_g2",
        "#version 300 es\nprecision highp float;\nuniform sampler2D s[2];\nin vec2 uv;\nout vec4 c;\nvoid main(){ for (int i = 0; i < 2; i++) { c = texture(s[i], uv); } }\n",
        f, g2,
    );
    check_ok!(
        "sampler_const_g2",
        "#version 300 es\nprecision highp float;\nuniform sampler2D s[2];\nin vec2 uv;\nout vec4 c;\nvoid main(){ c = texture(s[1], uv); }\n",
        f, g2,
    );
    // struct varying/uniform mismatches link
    let vs_struct_var = "#version 300 es\nprecision highp float;\nstruct S { float a; vec2 b; };\nout S v;\nvoid main(){ v.a = 1.0; v.b = vec2(0.0); gl_Position = vec4(0.0); }\n";
    let fs_struct_var = "#version 300 es\nprecision highp float;\nstruct S { float a; vec3 b; };\nin S v;\nout vec4 c;\nvoid main(){ c = vec4(v.a, v.b); }\n";
    if compile_and_link(vs_struct_var, fs_struct_var).is_ok() {
        fails.push("struct_varying_mismatch linked".into());
    }
    let vs_u = "#version 300 es\nprecision highp float;\nstruct info { vec4 pos; };\nuniform info uni;\nvoid main(){ gl_Position = uni.pos; }\n";
    let fs_u_name = "#version 300 es\nprecision highp float;\nstruct info2 { vec4 pos; };\nuniform info2 uni;\nin vec4 p;\nout vec4 c;\nvoid main(){ c = uni.pos; }\n";
    if compile_and_link(vs_u, fs_u_name).is_ok() {
        fails.push("struct_uniform_name_mismatch linked".into());
    }
    let fs_u_field = "#version 300 es\nprecision highp float;\nstruct info { vec4 pos1; };\nuniform info uni;\nout vec4 c;\nvoid main(){ c = uni.pos1; }\n";
    if compile_and_link(vs_u, fs_u_field).is_ok() {
        fails.push("struct_uniform_field_mismatch linked".into());
    }
    let vs_flat = "#version 300 es\nprecision highp float;\nflat out float v;\nvoid main(){ v = 1.0; gl_Position = vec4(0.0); }\n";
    let fs_smooth = "#version 300 es\nprecision highp float;\nin float v;\nout vec4 c;\nvoid main(){ c = vec4(v); }\n";
    if compile_and_link(vs_flat, fs_smooth).is_ok() {
        fails.push("interpolation mismatch linked".into());
    }
    // unnamed struct uniform (ESSL1) must compile/link
    let vs_unnamed = "uniform struct { float f; vec4 v; } u_struct;\nvoid main(){ gl_Position = u_struct.f * u_struct.v; }\n";
    check_ok!("unnamed_struct_vs", vs_unnamed, v, g1);
    check_ok!(
        "struct_member_precision",
        "precision mediump float;\nstruct S { highp int i; };\nvoid main(){ S s; s.i = 1; gl_FragColor = vec4(float(s.i)); }\n",
        f, g1,
    );
    check_fail!(
        "struct_member_uniform",
        "precision mediump float;\nstruct S { uniform int i; } s1;\nvoid main(){}\n",
        f,
        g1,
    );
    check_fail!(
        "struct_member_const",
        "precision mediump float;\nstruct S { const int i; } s1;\nvoid main(){}\n",
        f,
        g1,
    );
    check_fail!(
        "struct_member_flat_es3",
        "#version 300 es\nprecision mediump float;\nstruct S { flat int i; } s1;\nout vec4 c;\nvoid main(){ c = vec4(0.0); }\n",
        f, g2,
    );

    // ESSL 3.00 texture overloads: cube gradients, projective 3D and offset-bias forms.
    let tex_shaders = [
        (
            "cube_grad",
            "#version 300 es\nprecision highp float;\nuniform samplerCube s;\nin vec3 d;\nout vec4 c;\nvoid main(){ c = textureGrad(s, d, d, d); }\n",
        ),
        (
            "proj_bias",
            "#version 300 es\nprecision highp float;\nuniform sampler2D s;\nin vec3 p;\nout vec4 c;\nvoid main(){ c = textureProj(s, p, 1.0); }\n",
        ),
        (
            "proj_3d",
            "#version 300 es\nprecision highp float;\nprecision highp sampler3D;\nuniform sampler3D s;\nin vec4 p;\nout vec4 c;\nvoid main(){ c = textureProj(s, p) + textureProj(s, p, 1.0) + textureProjLod(s, p, 1.0) + textureProjGrad(s, p, p.xyz, p.xyz); }\n",
        ),
        (
            "offset_bias",
            "#version 300 es\nprecision highp float;\nuniform sampler2D s;\nin vec2 uv;\nout vec4 c;\nvoid main(){ c = textureOffset(s, uv, ivec2(1), 1.0) + textureProjOffset(s, vec3(uv, 1.0), ivec2(1), 1.0); }\n",
        ),
        (
            "grad_offset",
            "#version 300 es\nprecision highp float;\nprecision highp sampler3D;\nuniform sampler3D s;\nin vec3 uv;\nout vec4 c;\nvoid main(){ c = textureGradOffset(s, uv, uv, uv, ivec3(1)) + textureLodOffset(s, uv, 1.0, ivec3(1)) + textureProjGradOffset(s, vec4(uv, 1.0), uv, uv, ivec3(1)) + textureProjLodOffset(s, vec4(uv, 1.0), 1.0, ivec3(1)); }\n",
        ),
    ];
    for (name, src) in tex_shaders {
        check_ok!(name, src, f, g2);
    }
    // scalar to mat4x2 diagonal
    let mat_src = "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ mat4x2 m = mat4x2(2.0); c = vec4(m[0][0], m[1][1], m[2][0], m[0][1]); }\n";
    match compile(mat_src, f, g2) {
        Ok(_) => {
            let out = run_fragment_uniforms(mat_src, g2, &[], &NullSampler);
            let a = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
            if a != [2.0, 2.0, 0.0, 0.0] {
                fails.push(format!("mat4x2(2.0) got {a:?}"));
            }
        }
        Err(e) => fails.push(format!("mat4x2 ctor: {e}")),
    }
    // builtin constants values
    let const_src = "#version 300 es\nprecision highp float;\nout vec4 c;\nvoid main(){ c = vec4(float(gl_MaxVertexTextureImageUnits), float(gl_MaxCombinedTextureImageUnits), float(gl_MaxVertexOutputVectors), float(gl_MaxFragmentInputVectors)); }\n";
    match compile(const_src, f, g2) {
        Ok(_) => {
            let out = run_fragment_uniforms(const_src, g2, &[], &NullSampler);
            let a = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
            if a != [16.0, 32.0, 16.0, 16.0] {
                fails.push(format!("builtin consts got {a:?}"));
            }
        }
        Err(e) => fails.push(format!("builtin consts: {e}")),
    }
    for fail in &fails {
        eprintln!("DIAG: {fail}");
    }
    assert!(fails.is_empty(), "{} diag failures", fails.len());
}

#[test]
fn type_specifier_arrays_declare_construct_return_and_index() {
    let src = r#"#version 300 es
precision highp float;
uniform highp float[2] u_pair;
out vec4 fragColor;
float[3] rotate3(vec3 a) { return float[3](a.z, a.x, a.y); }
bool takesArray(float[2] a) { return a[0] == 4.0 && a[1] == 5.0; }
void main() {
  float[3] v = rotate3(vec3(1.0, 2.0, 3.0));
  float a[] = v;
  float b[2] = float[2](u_pair[0], u_pair[1]);
  float len = float((v).length());
  bool ok = takesArray(b) && float(a.length()) == 3.0 && len == 3.0
    && (v == float[3](3.0, 1.0, 2.0));
  fragColor = vec4(ok ? 1.0 : 0.0, v[1], b[1], 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[4.0, 5.0], &NullSampler);
    let lanes = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
    assert_eq!(lanes, [1.0, 1.0, 5.0, 1.0]);
    // Negative controls: arrays of arrays and ESSL 1.00 array syntax are rejected.
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ float[2] a[2]; }",
        ShaderStage::Fragment,
        GlApi::WebGl2
    )
    .contains("arrays of arrays"));
    assert!(err(
        "precision highp float;\nvoid main(){ float[2] a; gl_FragColor = vec4(1.0); }",
        ShaderStage::Fragment,
        GlApi::WebGl1
    )
    .contains("GLSL ES 3.00"));
    assert!(err(
        "precision highp float;\nvoid main(){ float a[2] = float[2](1.0, 2.0); gl_FragColor = vec4(1.0); }",
        ShaderStage::Fragment,
        GlApi::WebGl1
    )
    .contains("GLSL ES 3.00"));
}

#[test]
fn switch_const_labels_and_label_without_statement() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  const int t = 2;
  int r = 0;
  switch (2) {
    case int(0.0): r = 10; break;
    case 2 - 1: r = 20; break;
    case 3 & (1 << 1): r = 30; break;
    case t + 1: r = 40; break;
    default: r = 50; break;
  }
  fragColor = vec4(float(r), 0.0, 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 30.0);
    let e = err(
        "#version 300 es\nprecision highp float;\nvoid main(){ switch(1){ case 1: } }",
        ShaderStage::Fragment,
        GlApi::WebGl2,
    );
    assert!(e.contains("followed by a statement"), "{e}");
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ switch(1.0){ case 1: break; } }",
        ShaderStage::Fragment,
        GlApi::WebGl2
    )
    .contains("integer"));
}

#[test]
fn dynamic_indexing_of_vectors_matrices_structs_and_out_params() {
    let src = r#"#version 300 es
precision highp float;
uniform int u_zero;
out vec4 fragColor;
struct Light { int unused; vec3 color; };
void bump(inout float f) { f = f + 2.5; }
void main() {
  mat2 m = mat2(0.0, 0.0, 0.0, 1.0);
  float a = m[u_zero + 1][u_zero + 1];
  vec4 v = vec4(1.0, 2.0, 3.0, 4.0);
  bump(v[u_zero + 2]);
  Light lights[2];
  lights[0].color = vec3(0.0);
  lights[1].color = vec3(0.5);
  int i = u_zero + 1;
  float c = lights[i].color.r;
  fragColor = vec4(a, v[2], c, 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[0.0], &NullSampler);
    let lanes = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
    assert_eq!(lanes, [1.0, 5.5, 0.5, 1.0]);
}

#[test]
fn short_circuit_loop_condition_skips_broken_iteration_and_while_declares() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int calls = 0;
bool foo() { ++calls; return true; }
void main() {
  int iterations = 0;
  while (bool go = (iterations < 10)) {
    ++iterations;
    if (iterations >= 10) { break; }
  }
  for (int i = 0; i < 10; ++i) {
    if (i >= 10) break;
  }
  fragColor = vec4(0.0, float(calls), float(iterations), 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][2].to_array()[0], 10.0);
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int calls = 0;
bool foo() { ++calls; return true; }
void main() {
  int iterations = 0;
  while (iterations < 10) {
    ++iterations;
    if (iterations >= 10) { break; }
  }
  int i = 0;
  for (; i < 3; ++i) {
    bool stop = (i == 2);
    if (stop) break;
  }
  fragColor = vec4(0.0, float(calls), float(i), 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][1].to_array()[0], 0.0);
    assert_eq!(out[0][2].to_array()[0], 2.0);
    // A break must not re-run a side-effecting condition for lanes that exited.
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int side = 0;
bool foo() { ++side; return true; }
void main() {
  int n = 0;
  while (foo()) {
    ++n;
    if (n >= 10) break;
  }
  fragColor = vec4(0.0, float(side), float(n), 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][1].to_array()[0], 10.0);
}

#[test]
fn scoping_rejects_redeclarations_and_accepts_while_condition_variables() {
    let f = ShaderStage::Fragment;
    let g3 = GlApi::WebGl2;
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ int a; float a; }",
        f,
        g3
    )
    .contains("redeclaration"));
    ok(
        "#version 300 es\nprecision highp float;\nvoid main(){ int a = 3; for(int a=0;a<1;a++){} a = 4; }",
        f,
        g3,
    );
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ for(int i=0;i<1;i++){ int i = 2; } }",
        f,
        g3
    )
    .contains("redeclaration"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nfloat f(float k){ int k = 1; return k; }\nout vec4 o; void main(){ o = vec4(f(1.0)); }",
        f,
        g3
    )
    .contains("redeclaration"));
    ok(
        "#version 300 es\nprecision highp float;\nfloat f(float k){ { int k = 1; } return k; }\nvoid main(){}",
        f,
        g3,
    );
    ok(
        "#version 300 es\nprecision highp float;\nint a = 5;\nvoid main(){ int i=0; while(bool a = (i < 1)){ i++; } }",
        f,
        g3,
    );
    // ESSL 1.00 still rejects type-specifier arrays and struct varyings.
    assert!(err(
        "precision highp float;\nvarying struct S { float x; } v; void main(){ gl_FragColor = vec4(1.0); }",
        f,
        GlApi::WebGl1
    )
    .contains("varying"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nstruct S{float a;}; struct T{S s;}; out T v; void main(){}",
        ShaderStage::Vertex,
        g3
    )
    .contains("nested struct"));
}

#[test]
fn frontend_rules_uint_conversion_param_order_cube_shadow_and_blocks() {
    let f = ShaderStage::Fragment;
    let g3 = GlApi::WebGl2;
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ int value = 7u; }",
        f,
        g3
    )
    .contains("signed"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid main(){ uint value = 7; }",
        f,
        g3
    )
    .contains("signed"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nvoid f(mediump out float x){ x = 1.0; }",
        f,
        g3
    )
    .contains("out of order"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nuniform highp samplerCubeShadow s;\nvoid main(){ float x = textureLod(s, vec4(0.0), 0.0); }",
        f,
        g3
    )
    .contains("textureLod"));
    assert!(err(
        "#version 300 es\nprecision highp float;\nuniform Block { invariant mediump float val; }; void main(){}",
        f,
        g3
    )
    .contains("invariant"));
    for src in [
        "#version 300 es\nprecision mediump float;\nvoid main(){ float value = 1f; }",
        "#version 300 es\nprecision mediump float;\nvoid main(){ float value = 1F; }",
    ] {
        assert!(err(src, f, g3).contains("invalid number"), "{src}");
    }
    let vs = "#version 300 es\nstruct S { mediump float a; }; struct T { S s; }; out T var; void main(){ gl_Position = vec4(0.0); }";
    assert!(err(vs, ShaderStage::Vertex, g3).contains("nested struct"));
    let vs = "#version 300 es\nstruct S { mediump int a; }; flat out S var[2]; void main(){ gl_Position = vec4(0.0); }";
    assert!(err(vs, ShaderStage::Vertex, g3).contains("array"));
    // Negative controls: valid parameter orders and struct varyings compile.
    ok(
        "#version 300 es\nprecision highp float;\nfloat f(const in lowp float x){ return x; } out vec4 o; void main(){ o = vec4(f(1.0)); }",
        f,
        g3,
    );
    ok(
        "#version 300 es\nprecision highp float;\nprecision highp int;\nstruct S { mediump float a; }; out S v; void main(){ v.a = 1.0; }",
        ShaderStage::Vertex,
        g3,
    );
    ok(
        "#version 300 es\nprecision highp float;\nprecision highp int;\nstruct S { mediump float a; }; in S v; layout(location=0) out vec4 c; void main(){ c = vec4(v.a); }",
        f,
        g3,
    );
}

#[test]
fn array_return_expressions_compile_and_evaluate() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int g = 0;
int[2] plus() { ++g; return int[2](g, g); }
bool isOne(int[2] a) { return a[0] == 1 && a[1] == 1; }
int[2] foo() { ++g; return int[2](g, g); }
int[2] bar(int addition) { g += addition; return foo(); }
void main() {
  plus();
  bool unused = g == 1;
  g = 0;
  bool compared = plus() == int[2](1, 1);
  g = 0;
  bool passed = isOne(plus());
  g = 0;
  int a[2] = bar(1);
  bool returned = g == 2 && a[0] == 2 && a[1] == 2;
  int b[2] = int[2](4, 5);
  int c[2] = int[2](4, 5);
  bool seq = ((g = 1), (b == c));
  int len = (b = int[2](7, 8)).length() + (bar(0)).length();
  fragColor = vec4(
    unused && compared && passed && returned && seq ? 1.0 : 0.0,
    float(a[0]),
    float(len),
    float(g)
  );
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    let lanes = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
    assert_eq!(lanes, [1.0, 2.0, 4.0, 2.0]);
    let index = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int calls = 0;
float[2] functionReturnArray() {
  ++calls;
  return float[2](float(calls), 1.0);
}
void main() {
  float c = (functionReturnArray())[0];
  int i = 1;
  float c2 = 0.0;
  while (bool(c2 = functionReturnArray()[0]) && i < 3) { ++i; }
  fragColor = vec4(c, float(calls), c2, 1.0);
}
"#;
    let out = run_fragment_uniforms(index, GlApi::WebGl2, &[], &NullSampler);
    let lanes = [0, 1, 2].map(|i| out[0][i].to_array()[0]);
    assert_eq!(lanes, [1.0, 4.0, 4.0]);
}

#[test]
fn short_circuit_loop_conditions_keep_side_effects_once() {
    let src = r#"#version 300 es
precision highp float;
uniform bool u;
out vec4 fragColor;
int side = 0;
bool foo() { ++side; return true; }
void main() {
  int iterations = 0;
  while (u && foo()) {
    ++iterations;
    if (iterations >= 10) break;
  }
  bool ok = (u && side == 10) || (!u && side == 0);
  fragColor = vec4(0.0, ok ? 1.0 : 0.0, 0.0, 1.0);
}
"#;
    for (u, expected) in [(1.0, 1.0), (0.0, 1.0)] {
        let out = run_fragment_uniforms(src, GlApi::WebGl2, &[u], &NullSampler);
        assert_eq!(out[0][1].to_array()[0], expected, "u={u}");
    }
    let for_loop = r#"#version 300 es
precision highp float;
uniform bool u;
out vec4 fragColor;
int side = 0;
bool foo() { ++side; return true; }
void main() {
  int iterations = 0;
  for (int i = 0; true; u && foo()) {
    ++iterations;
    if (iterations > 10) break;
  }
  bool ok = (u && side == 10) || (!u && side == 0);
  fragColor = vec4(0.0, ok ? 1.0 : 0.0, 0.0, 1.0);
}
"#;
    for (u, expected) in [(1.0, 1.0), (0.0, 1.0)] {
        let out = run_fragment_uniforms(for_loop, GlApi::WebGl2, &[u], &NullSampler);
        assert_eq!(out[0][1].to_array()[0], expected, "u={u}");
    }
}

#[test]
fn active_uniform_type_queries_cover_every_declared_type() {
    let scalar = [
        ("float", "float(uniformValue)"),
        ("vec2", "float(uniformValue.x)"),
        ("vec3", "float(uniformValue.x)"),
        ("vec4", "float(uniformValue.x)"),
        ("int", "float(uniformValue)"),
        ("ivec2", "float(uniformValue.x)"),
        ("ivec3", "float(uniformValue.x)"),
        ("ivec4", "float(uniformValue.x)"),
        ("uint", "float(uniformValue)"),
        ("uvec2", "float(uniformValue.x)"),
        ("uvec3", "float(uniformValue.x)"),
        ("uvec4", "float(uniformValue.x)"),
        ("mat2", "float(uniformValue[0][0])"),
        ("mat3", "float(uniformValue[0][0])"),
        ("mat4", "float(uniformValue[0][0])"),
        ("mat2x3", "float(uniformValue[0][0])"),
        ("mat2x4", "float(uniformValue[0][0])"),
        ("mat3x2", "float(uniformValue[0][0])"),
        ("mat3x4", "float(uniformValue[0][0])"),
        ("mat4x2", "float(uniformValue[0][0])"),
        ("mat4x3", "float(uniformValue[0][0])"),
    ];
    for (decl, getter) in scalar {
        let src = format!(
            "#version 300 es\nuniform highp {decl} uniformValue;\nlayout(location = 0) out mediump vec4 fragColor;\nvoid main(){{ fragColor = vec4({getter}); }}\n"
        );
        ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
    }
    for (decl, getter) in [
        ("bool", "float(uniformValue)"),
        ("bvec2", "float(uniformValue.x)"),
        ("bvec3", "float(uniformValue.x)"),
        ("bvec4", "float(uniformValue.x)"),
    ] {
        let src = format!(
            "#version 300 es\nuniform {decl} uniformValue;\nlayout(location = 0) out mediump vec4 fragColor;\nvoid main(){{ fragColor = vec4({getter}); }}\n"
        );
        ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
    }
    for decl in [
        "sampler2D",
        "sampler3D",
        "samplerCube",
        "sampler2DShadow",
        "sampler2DArray",
        "sampler2DArrayShadow",
        "samplerCubeShadow",
        "isampler2D",
        "isampler3D",
        "isamplerCube",
        "isampler2DArray",
        "usampler2D",
        "usampler3D",
        "usamplerCube",
        "usampler2DArray",
    ] {
        let src = format!(
            "#version 300 es\nuniform highp {decl} uniformValue;\nlayout(location = 0) out mediump vec4 fragColor;\nvoid main(){{ fragColor = vec4(float(textureSize(uniformValue, 0).r)); }}\n"
        );
        ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
    }
    let src = "#version 300 es\nuniform highp float[2] uniformValue;\nlayout(location = 0) out mediump vec4 fragColor;\nvoid main(){ fragColor = vec4(uniformValue[1]); }\n";
    ok(src, ShaderStage::Fragment, GlApi::WebGl2);
}

#[test]
fn linked_uniform_blocks_must_match_members_and_layout() {
    let vs_body = "void main(){ res = val.x; gl_Position = vec4(0.0); }";
    let fs_body = "void main(){ o = vec4(val); }";
    let vs = |block: &str| format!("#version 300 es\n{block}\nout mediump float res;\n{vs_body}\n");
    let fs = |block: &str| {
        format!(
            "#version 300 es\n{block}\nprecision mediump float;\nin mediump float res;\nout vec4 o;\n{fs_body}\n"
        )
    };
    let good = "uniform Block { highp vec4 val; };";
    let missing = "uniform Block { highp vec4 val; lowp uint u; };";
    let row = "layout(row_major) uniform Block { highp vec4 val; };";
    let col = "layout(column_major) uniform Block { highp vec4 val; };";
    assert!(crate::shader::compile_and_link(&vs(good), &fs(good), GlApi::WebGl2, &[]).is_ok());
    assert!(crate::shader::compile_and_link(&vs(good), &fs(missing), GlApi::WebGl2, &[]).is_err());
    assert!(crate::shader::compile_and_link(&vs(row), &fs(col), GlApi::WebGl2, &[]).is_err());
    let row_mat = "layout(row_major) uniform Block { highp mat3 val; };";
    let col_mat = "layout(column_major) uniform Block { highp mat3 val; };";
    assert!(
        crate::shader::compile_and_link(&vs(row_mat), &fs(col_mat), GlApi::WebGl2, &[]).is_err()
    );
    let row_member = "uniform Block { layout(row_major) highp mat3 val; };";
    let col_member = "uniform Block { layout(column_major) highp mat3 val; };";
    assert!(
        crate::shader::compile_and_link(&vs(row_member), &fs(col_member), GlApi::WebGl2, &[])
            .is_err()
    );
}

#[test]
fn constant_expressions_fold_vector_index_and_swizzle() {
    let src = r#"#version 300 es
precision highp float;
uniform float in0;
out vec4 fragColor;
void main() {
  const int a[max(-1, 1)] = int[1](7);
  const int _0 = int(sin(0.0));
  const int _1 = int(1.0);
  const int _2 = 2 + int(float(_0 > _1));
  const int _3 = min(gl_MaxVertexAttribs, 16) / 4 - 1;
  const int _4 = min(gl_MaxDrawBuffers, 4);
  const ivec4 nums = ivec4(0, 1, 2, 3);
  int out0 = 100;
  switch (int(in0)) {
    case ivec3(_1).x: out0 = 3 * 18 / 9 - 5; break;
    case nums[_2]: out0 = int(length(vec4(1.0)) + 0.001); break;
    case _3: out0 = 3; break;
    case clamp(_4, 1, 6): out0 = 10; break;
    case max(3, 5): out0 = 10; break;
    default: out0 = 100;
  }
  fragColor = vec4(float(a[0] + out0), 0.0, 0.0, 1.0);
}
"#;
    for (input, expected) in [(1.0, 8.0), (2.0, 9.0), (4.0, 17.0)] {
        let out = run_fragment_uniforms(src, GlApi::WebGl2, &[input], &NullSampler);
        assert_eq!(out[0][0].to_array()[0], expected, "in0={input}");
    }
}

#[test]
fn es3_float_suffixes_es1_builtin_overloads_scoping_and_uint_sequence() {
    let f = ShaderStage::Fragment;
    let f_suffix = r#"#version 300 es
precision mediump float;
out vec4 fragColor;
void main() { fragColor = vec4(1.0f, 0.5F, 1e-1f, 1.0); }
"#;
    assert!(compile(f_suffix, f, GlApi::WebGl2).is_ok());

    let es1_overload = r#"precision mediump float;
vec4 abs() { return vec4(0.0, 1.0, 0.0, 1.0); }
void main() { gl_FragColor = abs(); }
"#;
    assert!(compile(es1_overload, f, GlApi::WebGl1).is_ok());
    let es3_overload = r#"#version 300 es
precision mediump float;
out vec4 o;
float sin(float x) { return x; }
void main() { o = vec4(sin(1.0)); }
"#;
    assert!(compile(es3_overload, f, GlApi::WebGl2).is_err());

    let local_shadow_fn = r#"precision mediump float;
float sq(float x) { return x * x; }
void main() { float sq = sq(2.0); gl_FragColor = vec4(sq, 0.0, 0.0, 1.0); }
"#;
    assert!(compile(local_shadow_fn, f, GlApi::WebGl1).is_ok());

    let nested_struct = r#"precision mediump float;
struct S { float u; };
void main() {
    S S;
    {
        struct S { float a; };
        S inner;
        inner.a = 1.0;
        gl_FragColor = vec4(inner.a, 0.0, 0.0, 1.0);
    }
}
"#;
    assert!(compile(nested_struct, f, GlApi::WebGl1).is_ok());

    let uint_seq = r#"#version 300 es
precision mediump float;
uniform vec4 u_in;
out vec4 o;
void main() {
    uint in1 = uint(u_in.y);
    uint res = uint(0.0);
    res = (u_in.x + u_in.z, in1 + in1);
    o = vec4(float(res), 0.0, 0.0, 1.0);
}
"#;
    assert!(compile(uint_seq, f, GlApi::WebGl2).is_ok());
}

#[test]
fn cross_vertex_fast_kernel_matches_vm_on_special_values() {
    let vs = r#"#version 300 es
in highp vec3 a;
in highp vec3 b;
flat out highp vec3 o;
void main() { o = cross(a, b); gl_Position = vec4(0.0); }
"#;
    let fs = r#"#version 300 es
precision highp float;
flat in highp vec3 o;
out vec4 c;
void main() { c = vec4(o, 1.0); }
"#;
    let prog = crate::shader::compile_and_link(vs, fs, GlApi::WebGl2, &[]).expect("links");
    let special = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -0.0,
        0.5,
        -2.0,
    ];
    let slots =
        crate::shader::ir::vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
    let kernel = crate::shader::vs_fast::VsFastKernel::detect(&prog.vs);
    let kernel = kernel.expect("cross shader should use the fast kernel");
    let mut plan = kernel
        .prepare_with_scratch(
            &mut crate::shader::vs_fast::VsFastScratch::default(),
            &[],
            0,
        )
        .expect("plan");
    for &x in &special {
        for &y in &special {
            let mut inputs = [Lane16::zero(); 64];
            for lane in 0..16 {
                let a = x;
                let b = y;
                let mut set = |slot: usize, v: f32| {
                    let mut arr = inputs[slot].to_array();
                    arr[lane] = v;
                    inputs[slot] = Lane16::from_array(arr);
                };
                set(0, a);
                set(1, y);
                set(2, x);
                set(4, b);
                set(5, x);
                set(6, y);
            }
            plan.bind_lanes(&inputs);
            let mut actual = vec![Lane16::zero(); slots];
            plan.exec_16(&inputs, &mut actual);
            let mut vm = ShaderVm::new();
            vm.init_draw(&prog.vs, &[], &NullSampler);
            let builtins = crate::shader::vm::VertexBuiltins {
                vertex_id: Lane16::zero(),
                instance_id: Lane16::zero(),
            };
            let mut expected = vec![Lane16::zero(); slots];
            vm.exec_vertex(
                &prog.vs,
                &[],
                &NullSampler,
                &builtins,
                &inputs,
                &mut expected,
            );
            for (slot, (want, got)) in expected.iter().zip(&actual).enumerate() {
                let want = want.to_array();
                let got = got.to_array();
                for lane in 0..16 {
                    let same = want[lane].to_bits() == got[lane].to_bits()
                        || (want[lane].is_nan() && got[lane].is_nan());
                    assert!(
                        same,
                        "x={x} y={y} slot {slot} lane {lane}: vm {:?} fast {:?}",
                        want, got
                    );
                }
            }
        }
    }
}

#[test]
fn inverse_mat2_is_adjugate_and_dynamic_increment_runs_index_once() {
    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  mat2 m = mat2(1.0, 2.0, 3.0, 4.0);
  mat2 inv = inverse(m);
  fragColor = vec4(inv[0][0], inv[0][1], inv[1][0], inv[1][1]);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    let lanes = [0, 1, 2, 3].map(|i| out[0][i].to_array()[0]);
    assert_eq!(lanes, [-2.0, 1.0, 1.5, -0.5]);

    let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
int side = 0;
int pick() { ++side; return 1; }
void main() {
  vec4[2] v;
  v[0] = vec4(0.0);
  v[1] = vec4(0.0, 2.0, 0.0, 0.0);
  v[pick()][pick()]++;
  fragColor = vec4(v[1][1], float(side), 0.0, 1.0);
}
"#;
    let out = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
    assert_eq!(out[0][0].to_array()[0], 3.0);
    assert_eq!(out[0][1].to_array()[0], 2.0);
}

#[test]
fn uniform_loop_derivatives_keep_inactive_quad_lanes_in_sync() {
    let dx = 0.215_784_44f32;
    let dy = 0.172_839_1f32;
    let v = Lane16::from_array(core::array::from_fn(|i| {
        let q = i / 4;
        let x = (i % 2) as f32 * dx;
        let y = ((i / 2) % 2) as f32 * dy;
        -37.0 + q as f32 * 0.01 + x + y
    }));
    for (func, expected) in [("dFdx", dx), ("fwidth", dx + dy)] {
        let src = format!(
            r#"#version 300 es
precision mediump float;
in mediump float v_coord;
out mediump vec4 o_color;
uniform mediump float u_scale;
uniform mediump float u_bias;
uniform int ui_two;
void main() {{
  mediump float res = float(0.0);
  for (int i = 0; i < ui_two; i++)
    res += {func}(v_coord * float(i));
  res = res * u_scale + u_bias;
  o_color = vec4(res, 0.0, 0.0, 1.0);
}}
"#
        );
        let raw = ok(&src, ShaderStage::Fragment, GlApi::WebGl2);
        let mut shader = optimize_and_verify(raw).expect("opt");
        let uniforms = raw_uniform_slots(&shader, &[1.0f32, 0.0, 2.0]);
        shader.compact_for_program();
        for cov in [1u32, 2, 3, 5, 8, 0xf, 0x3, 0x6] {
            let active = Lane16::from_array(core::array::from_fn(|i| {
                f32::from_bits(if cov & (1 << i) != 0 { u32::MAX } else { 0 })
            }));
            let mut vm = ShaderVm::new();
            vm.init_draw(&shader, &uniforms, &NullSampler);
            let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let alive = vm.exec_fragment(
                &shader,
                &uniforms,
                &NullSampler,
                &fragment_builtins(),
                &[v],
                active,
                &mut outputs,
            );
            assert!(alive.all_true());
            for lane in 0..16 {
                if cov & (1 << lane) == 0 {
                    continue;
                }
                let got = outputs[0][0].to_array()[lane];
                assert!(
                    (got - expected).abs() < 1e-4,
                    "{func} cov={cov:#x} lane {lane}: got {got}, want {expected}"
                );
            }
        }
        // Negative control: zero loop trips leave the accumulator untouched.
        let mut vm = ShaderVm::new();
        let mut zero_uniforms = uniforms;
        zero_uniforms[2] = 0.0;
        vm.init_draw(&shader, &zero_uniforms, &NullSampler);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        vm.exec_fragment(
            &shader,
            &zero_uniforms,
            &NullSampler,
            &fragment_builtins(),
            &[v],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(outputs[0][0].to_array(), [0.0; 16]);
    }
}

#[test]
fn ogles_build_shader_regressions() {
    let f = ShaderStage::Fragment;
    let v = ShaderStage::Vertex;
    let g1 = GlApi::WebGl1;

    // Local structs after qualifiers, including one with no variable and a const instance.
    ok(
        "void main(){ const struct s8 { int i; }; const struct s { int i; } x = s(4); gl_Position = vec4(float(x.i)); }",
        v,
        g1,
    );
    // Parenthesized swizzle lvalues support prefix and postfix increment/decrement.
    ok(
        "precision mediump float; void main(){ vec2 a = vec2(1.0); vec4 b = vec4(1.0); (a.xy)++; ++(a.xy); (b.x)--; gl_FragColor = vec4(a, b.x, b.y); }",
        f,
        g1,
    );
    // An array value may stand alone, but a struct value may not.
    ok(
        "precision mediump float; uniform mat4 m[2]; void main(){ m; gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; struct S { float x; }; uniform S u; void main(){ u; gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );

    // Empty structs, duplicate #version, macro redefinition, float array sizes, integer
    // attributes, const out parameters and writes to const parameters are all rejected.
    err(
        "precision mediump float; void main(){ struct s { } s1; gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "#version 100\n#version 100\nprecision mediump float; void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "#define A 2\n#define A 3\nprecision mediump float; void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void main(){ const float index = 3.0; float f[index]; gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "attribute int i; void main(){ gl_Position = vec4(1.0); }",
        v,
        g1,
    );
    err(
        "precision mediump float; void function(const out int i){ i = 3; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void function(const inout int i){ i = 3; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void function(const int i){ i = 3; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
}

#[test]
fn unsigned_function_params_struct_fields_and_array_declarations() {
    let g2 = GlApi::WebGl2;
    let v = ShaderStage::Vertex;
    let f = ShaderStage::Fragment;
    let uint_fn = r#"#version 300 es
precision mediump float;
precision mediump int;
in highp vec4 dEQP_Position;
in float a_in0;
out float v_out0;
uint func (uint a) { return a*a; }
void main() {
  uint in0 = uint(a_in0);
  uint out0;
  out0 = func(in0);
  v_out0 = float(out0);
  gl_Position = dEQP_Position;
}
"#;
    ok(uint_fn, v, g2);
    ok(
        r#"#version 300 es
precision mediump float;
precision mediump int;
struct S { mediump uint a; };
flat out S var;
uniform uint u_in;
void main() { var.a = u_in; }
"#,
        v,
        g2,
    );
    ok(
        r#"#version 300 es
precision mediump float;
precision mediump int;
struct S { mediump uint a; };
flat in S var;
layout(location = 0) out vec4 c;
void main() { c = vec4(float(var.a)); }
"#,
        f,
        g2,
    );
    // Negative control: signed/unsigned mixing still fails.
    err(
        "#version 300 es\nprecision mediump float;\nprecision mediump int;\nint f(uint a){ return a; }\nout vec4 c;\nvoid main(){ c = vec4(1.0); }",
        f,
        g2,
    );

    // Empty declarations without a variable name, and invalid block member qualifiers fail.
    err(
        "#version 300 es\nprecision highp float;\nvoid main(){ int[]; }",
        f,
        g2,
    );
    err(
        "#version 300 es\nprecision highp float;\nvoid main(){ int[] a; }",
        f,
        g2,
    );
    for qualifier in ["in", "out", "const"] {
        let src = format!(
            "#version 300 es\nprecision highp float;\nuniform Block {{ {qualifier} highp float v; }};\nvoid main(){{}}"
        );
        err(&src, f, g2);
    }

    // Default uniform block layout is std140 across stages; explicit row_major still differs.
    let vs_default = "#version 300 es\nlayout(std140) uniform Block { highp vec4 val; };\nvoid main(){ gl_Position = val; }";
    let fs_default = "#version 300 es\nprecision highp float;\nuniform Block { highp vec4 val; };\nlayout(location = 0) out vec4 c;\nvoid main(){ c = val; }";
    crate::shader::compile_and_link(vs_default, fs_default, g2, &[])
        .expect("omitted block layout defaults to std140");
    let vs_row = "#version 300 es\nlayout(row_major) uniform Block { highp mat3 m; };\nvoid main(){ gl_Position = vec4(0.0); }";
    let fs_col = "#version 300 es\nprecision highp float;\nuniform Block { highp mat3 m; };\nlayout(location = 0) out vec4 c;\nvoid main(){ c = vec4(1.0); }";
    assert!(crate::shader::compile_and_link(vs_row, fs_col, g2, &[]).is_err());
}

#[test]
fn function_declaration_rules_and_ordering() {
    let f = ShaderStage::Fragment;
    let g1 = GlApi::WebGl1;
    let g2 = GlApi::WebGl2;
    err(
        "precision mediump float; void func(){ break; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void func(){ continue; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void func(){ return 1.0; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "precision mediump float; uniform float func(vec3 f) { return f.x; } void main(){ gl_FragColor = vec4(1.0); }",
        f,
        g1,
    );
    err(
        "#version 300 es\nprecision highp float;\nin float func(vec3 f) { return f.x; }\nout vec4 c; void main(){ c = vec4(1.0); }",
        f,
        g2,
    );
    // ES 1.00 rejects a repeated prototype; ES 3.00 permits matching redeclarations.
    err(
        "precision mediump float; float func(float x); float func(float x); float func(float x){ return x; } void main(){ gl_FragColor = vec4(func(1.0)); }",
        f,
        g1,
    );
    ok(
        "#version 300 es\nprecision highp float;\nint func (int x);\nint func (int);\nint func (int inp) { return inp; }\nout vec4 c;\nvoid main(){ c = vec4(float(func(1))); }",
        f,
        g2,
    );
    ok(
        "#version 300 es\nprecision highp float;\nfloat func(void){ return 1.0; }\nfloat func(void);\nout vec4 c;\nvoid main(){ c = vec4(func()); }",
        f,
        g2,
    );
    // Prototype/definition mismatches fail.
    err(
        "precision mediump float; void func(vec3 f); void main(){ gl_FragColor = vec4(1.0); } float func(vec3 f){ return f.x; }",
        f,
        g1,
    );
    err(
        "precision mediump float; void func(inout float f); void main(){ gl_FragColor = vec4(1.0); } void func(in float f){}",
        f,
        g1,
    );
    // Declarations must precede use; a prior prototype makes the call valid.
    err(
        "precision mediump float; void func(){ a = 2.0; } float a; void main(){ func(); gl_FragColor = vec4(a); }",
        f,
        g1,
    );
    err(
        "precision mediump float; float func(float x){ return S(x).val; } struct S { float val; }; void main(){ gl_FragColor = vec4(func(1.0)); }",
        f,
        g1,
    );
    err(
        "precision mediump float; void main(){ func(1.0); gl_FragColor = vec4(1.0); } void func(float f){}",
        f,
        g1,
    );
    ok(
        "precision mediump float; void func(float f); void main(){ func(1.0); gl_FragColor = vec4(1.0); } void func(float f){}",
        f,
        g1,
    );
}

#[test]
fn function_argument_copy_inout_and_evaluation_order() {
    let eval_order = r#"#version 300 es
precision mediump float;
precision mediump int;
uniform int in0;
out vec4 fragColor;
int g;
int modG(int v) { g += v; return v; }
int func(float a, int b, bool c, int d) {
  if (c) return b + int(a) + d; else return -1;
}
void main() {
  int out0 = func(float(g = in0), modG(2), --g > 0, g);
  fragColor = vec4(float(out0), 0.0, 0.0, 1.0);
}
"#;
    for (inp, want) in [(0.0, 3.0), (-1.0, -1.0), (3.0, 9.0), (5.0, 13.0)] {
        let got = red_channel(eval_order, &[inp]);
        assert_eq!(got, want, "eval order in0={inp}");
    }

    let local_inout = r#"#version 300 es
precision mediump float;
uniform vec4 in0;
out vec4 fragColor;
vec4 get(in float arr[4]) { return vec4(arr[0], arr[1], arr[2], arr[3]); }
void set(out float arr[4], vec4 val) { arr[0]=val.x; arr[1]=val.y; arr[2]=val.z; arr[3]=val.w; }
void negate(inout float arr[4]) { set(arr, -get(arr)); }
float absDiff(vec4 a, vec4 b) { vec4 d=abs(a-b); return max(max(d.x,d.y),max(d.z,d.w)); }
bool test(in float arr[4], vec4 ref) { return absDiff(get(arr), ref) < 0.1; }
bool isEqual(in float a[4], in float b[4]) { return absDiff(get(a), get(b)) < 0.1; }
float func(inout float a[4], inout float b[4]) {
  negate(a);
  return isEqual(a, b) ? 1.0 : -1.0;
}
void main() {
  float arr[4];
  set(arr, in0);
  float m = func(arr, arr);
  float n = float(test(arr, in0) || test(arr, -in0));
  fragColor = in0 * m * n;
}
"#;
    let out = run_fragment_uniforms(
        local_inout,
        GlApi::WebGl2,
        &[0.0, 1.0, 2.0, -4.0],
        &NullSampler,
    );
    let ch = [0, 1, 2, 3].map(|c| out[0][c].to_array()[0]);
    assert_eq!(ch, [0.0, -1.0, -2.0, 4.0], "local inout copy");

    let global_inout = r#"#version 300 es
precision mediump float;
uniform vec4 in0;
out vec4 fragColor;
vec4 get(in float arr[4]) { return vec4(arr[0], arr[1], arr[2], arr[3]); }
void set(out float arr[4], vec4 val) { arr[0]=val.x; arr[1]=val.y; arr[2]=val.z; arr[3]=val.w; }
void negate(inout float arr[4]) { set(arr, -get(arr)); }
float absDiff(vec4 a, vec4 b) { vec4 d=abs(a-b); return max(max(d.x,d.y),max(d.z,d.w)); }
bool test(in float arr[4], vec4 ref) { return absDiff(get(arr), ref) < 0.1; }
bool isEqual(in float a[4], in float b[4]) { return absDiff(get(a), get(b)) < 0.1; }
float func(in float a[4], in float b[4]) {
  negate(a);
  return isEqual(a, b) ? 1.0 : -1.0;
}
float arr[4];
void main() {
  set(arr, in0);
  float m = func(arr, arr);
  float n = float(test(arr, in0) || test(arr, -in0));
  fragColor = in0 * m * n;
}
"#;
    let out = run_fragment_uniforms(
        global_inout,
        GlApi::WebGl2,
        &[0.0, 1.0, 2.0, -4.0],
        &NullSampler,
    );
    let ch = [0, 1, 2, 3].map(|c| out[0][c].to_array()[0]);
    assert_eq!(ch, [0.0, -1.0, -2.0, 4.0], "global inout copy");
}

#[test]
fn fragment_array_dynamic_indexing_rules() {
    let local_frag = "precision mediump float; varying vec2 t; void main(){ float x[3]; x[0]=1.0; int idx=int(t.x); gl_FragColor=vec4(x[idx]); }";
    err(local_frag, ShaderStage::Fragment, GlApi::WebGl1);
    let uniform_frag = "precision mediump float; uniform float x[3]; varying vec2 t; void main(){ int idx=int(t.x); gl_FragColor=vec4(x[idx]); }";
    ok(uniform_frag, ShaderStage::Fragment, GlApi::WebGl1);
    let vertex_dyn = "attribute vec3 p; void main(){ float x[3]; x[0]=1.0; int idx=int(p.x); gl_Position=vec4(x[idx]); }";
    ok(vertex_dyn, ShaderStage::Vertex, GlApi::WebGl1);
    let local_frag_es3 = "#version 300 es\nprecision highp float;\nin vec2 t;\nout vec4 c;\nvoid main(){ float x[3]; x[0]=1.0; int idx=int(t.x); c=vec4(x[idx]); }";
    ok(local_frag_es3, ShaderStage::Fragment, GlApi::WebGl2);
}

#[test]
fn inactive_attributes_and_varyings_do_not_fail_link_limits() {
    let g2 = GlApi::WebGl2;
    let mut vs = String::from("#version 300 es\nprecision highp float;\n");
    for i in 0..12 {
        vs.push_str(&format!("in vec4 unused{i};\n"));
    }
    vs.push_str("in vec4 a_pos;\nout vec4 v0;\nout vec4 v1;\nout vec4 v2;\nout vec4 v3;\nout vec4 v4;\nout vec4 v5;\nout vec4 v6;\nout vec4 v7;\n");
    vs.push_str("void main(){ v0=a_pos; v1=a_pos; v2=a_pos; v3=a_pos; v4=a_pos; v5=a_pos; v6=a_pos; v7=a_pos; gl_Position=a_pos; }");
    let mut fs = String::from("#version 300 es\nprecision highp float;\n");
    for i in 0..8 {
        fs.push_str(&format!("in vec4 v{i};\n"));
    }
    fs.push_str("layout(location = 0) out vec4 c;\nvoid main(){ c = v0 + v1 + v2 + v3 + v4 + v5 + v6 + v7; }\n");
    crate::shader::compile_and_link(&vs, &fs, g2, &[]).expect("inactive declarations do not count");
    let vs_mismatch = r#"#version 300 es
precision highp float;
out mediump float var;
void main() { gl_Position = vec4(0.0); }
"#;
    let fs_match = r#"#version 300 es
precision mediump float;
in mediump float var;
layout(location = 0) out vec4 c;
void main() { c = vec4(var); }
"#;
    crate::shader::compile_and_link(vs_mismatch, fs_match, g2, &[])
        .expect("a fragment input may match a declared vertex output");
}
