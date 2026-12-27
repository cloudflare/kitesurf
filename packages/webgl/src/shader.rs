// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader compiler, optimizer, linker, and 16-wide SIMD128 VM.

pub mod builtins;
pub mod codegen;
pub mod extensions;
pub mod gale;
pub mod glsl;
pub mod ir;
pub mod lex;
pub mod link;
pub mod opt;
pub mod preprocess;
pub mod vm;
pub mod vs_fast;
pub mod wasm_emit;

use ir::{CompiledShader, GlApi, ShaderStage};
use link::{LinkedAttrib, LinkedUniform, LinkedVarying};

/// Optimized and verified linked WebGL program ready for the rasterizer and VM.
#[derive(Clone, Debug)]
pub struct CompiledProgram {
    pub vs: CompiledShader,
    pub fs: CompiledShader,
    pub attributes: Vec<LinkedAttrib>,
    pub uniforms: Vec<LinkedUniform>,
    pub varyings: Vec<LinkedVarying>,
    pub total_varying_slots: u16,
    pub vs_uniform_f32s: u16,
    pub fs_uniform_f32s: u16,
    pub flat_varying_mask: u64,
}

/// Compiles GLSL vertex + fragment source, links them, and runs optimization + verification.
/// Standalone callers have no context, so every shader extension is supported.
pub fn compile_and_link(
    vs_src: &str,
    fs_src: &str,
    api: GlApi,
    bound_attribs: &[(String, u32)],
) -> Result<CompiledProgram, String> {
    let extensions = extensions::ShaderExtensions::all();
    let vs_raw = glsl::compile_stage_with_extensions(vs_src, ShaderStage::Vertex, api, extensions)?;
    let fs_raw =
        glsl::compile_stage_with_extensions(fs_src, ShaderStage::Fragment, api, extensions)?;
    let linked = link::link_raw(vs_raw, fs_raw, bound_attribs)?;
    let vs = opt::optimize_and_verify(linked.vs)?;
    let fs = opt::optimize_and_verify(linked.fs)?;
    Ok(CompiledProgram {
        vs,
        fs,
        attributes: linked.attributes,
        uniforms: linked.uniforms,
        varyings: linked.varyings,
        total_varying_slots: linked.total_varying_slots,
        vs_uniform_f32s: linked.vs_uniform_f32s,
        fs_uniform_f32s: linked.fs_uniform_f32s,
        flat_varying_mask: linked.flat_varying_mask,
    })
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::math::Lane16;
    use crate::shader::ir::{MAX_MRT_OUTPUTS, NullSampler, vert_out};
    use crate::shader::vm::{FragmentBuiltins, ShaderVm, VertexBuiltins};
    use crate::texture::{BoundSamplers, TexDataType, TexFormat, Texture, TextureTarget, UnpackParams};

    #[test]
    fn glsl_compile_link_opt_vm_end_to_end() {
        let vs = r#"
            attribute vec3 a_pos;
            attribute vec2 a_uv;
            uniform mat4 u_mvp;
            varying vec2 v_uv;
            void main() {
                v_uv = a_uv;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }
        "#;
        let fs = r#"
            precision mediump float;
            uniform sampler2D u_tex;
            uniform vec4 u_tint;
            varying vec2 v_uv;
            void main() {
                vec4 c = texture2D(u_tex, v_uv);
                gl_FragColor = c * u_tint;
            }
        "#;
        let prog = compile_and_link(
            vs,
            fs,
            GlApi::WebGl1,
            &[("a_pos".into(), 0), ("a_uv".into(), 1)],
        )
        .expect("compile_and_link");

        // Run vertex shader with identity matrix on 16 vertices.
        let mut vm = ShaderVm::new();
        let identity = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        vm.init_draw(&prog.vs, &identity, &NullSampler);
        let mut vs_in = vec![Lane16::zero(); 8];
        vs_in[0] = Lane16::splat_f32(0.5);
        vs_in[1] = Lane16::splat_f32(-0.25);
        vs_in[2] = Lane16::splat_f32(0.0);
        vs_in[4] = Lane16::splat_f32(0.25);
        vs_in[5] = Lane16::splat_f32(0.75);
        let mut vs_out = vec![
            Lane16::zero();
            vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize
        ];
        let v_builtins = VertexBuiltins {
            vertex_id: Lane16::zero(),
            instance_id: Lane16::zero(),
        };
        vm.exec_vertex(
            &prog.vs,
            &identity,
            &NullSampler,
            &v_builtins,
            &vs_in,
            &mut vs_out,
        );
        assert!((vs_out[0].to_array()[0] - 0.5).abs() < 1e-5);
        assert!((vs_out[1].to_array()[0] + 0.25).abs() < 1e-5);
        assert!((vs_out[3].to_array()[0] - 1.0).abs() < 1e-5);

        // Run fragment shader with a 1x1 red texture and 0.5 tint.
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            1,
            1,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[255, 128, 0, 255]),
            UnpackParams::default(),
        )
        .expect("upload");
        let mut samplers = BoundSamplers {
            units: [None; ir::MAX_SAMPLERS],
            plans: [None; ir::MAX_SAMPLERS],
        };
        samplers.units[0] = Some((&tex, tex.sampler));
        let mut fs_uniforms = vec![0.0f32; prog.fs_uniform_f32s as usize];
        if let Some(u) = prog.uniforms.iter().find(|u| u.name == "u_tint") {
            let off = u.fs_offset.expect("u_tint fs offset") as usize;
            fs_uniforms[off..off + 4].copy_from_slice(&[0.5, 1.0, 1.0, 1.0]);
        }
        vm.init_draw(&prog.fs, &fs_uniforms, &samplers);
        let fs_in = vec![Lane16::splat_f32(0.5); prog.total_varying_slots as usize];
        let f_builtins = FragmentBuiltins {
            frag_coord_x: Lane16::splat_f32(0.5),
            frag_coord_y: Lane16::splat_f32(0.5),
            frag_coord_z: Lane16::splat_f32(0.5),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        let mut outs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &prog.fs,
            &fs_uniforms,
            &samplers,
            &f_builtins,
            &fs_in,
            Lane16::all_ones(),
            &mut outs,
        );
        assert!(alive.all_true());
        assert!(
            (outs[0][0].to_array()[0] - 0.5).abs() < 1e-2,
            "r={}",
            outs[0][0].to_array()[0]
        );
        assert!((outs[0][1].to_array()[0] - 128.0 / 255.0).abs() < 1e-2);
        assert!((outs[0][3].to_array()[0] - 1.0).abs() < 1e-2);
    }
}
