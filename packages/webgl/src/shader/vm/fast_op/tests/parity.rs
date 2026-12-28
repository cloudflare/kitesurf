// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{compile, run, sin_lane16_fast, try_lower, Tag};
use super::{assert_parity_masks, compiled, lowered_tags, parity_masks, test_inputs};
use crate::math::{Lane16, Lane4};
use crate::shader::glsl::compile_stage;
use crate::shader::ir::{
    CompiledShader, GlApi, NullSampler, Op, ShaderStage, MAX_MRT_OUTPUTS, MAX_OUTS,
};
use crate::shader::opt::optimize_and_verify;
use crate::shader::vm::{
    exec_rare_math, exec_sample, run_impl, Ctx, FastRegs, FragmentBuiltins, LaneMasks, Outs,
    ShaderVm, SliceRegs, FAST_REG_CAP,
};

/// Interleave-safe `VecFmaddFloorFract` windows take the single-pass path; overlapping
/// windows clear the flag and keep the three-pass fallback, both bit-exact to the wide ops.
#[test]
fn vec_fmadd_floor_fract_safe_and_alias_windows_match_the_wide_stream() {
    use crate::shader::ir::VecUnOp;
    let cases: [(u16, u16, u16, u16, u16, bool); 8] = [
        (12, 14, 16, 0, 4, true),
        (12, 4, 16, 0, 4, true),
        (12, 14, 12, 0, 4, true),
        (12, 12, 16, 0, 4, false),
        (12, 1, 16, 0, 4, false),
        (12, 14, 13, 0, 4, false),
        (12, 15, 14, 0, 4, false),
        (12, 14, 5, 0, 4, false),
    ];
    for (dst, fdst, frdst, a, c, safe) in cases {
        let count = 2u8;
        let s = 8u16;
        let mut ops = Vec::new();
        for k in 0..u16::from(count) {
            ops.push(Op::LoadInput {
                dst: a + k,
                slot: k % 3,
            });
            ops.push(Op::LoadInput {
                dst: c + k,
                slot: (k + 1) % 3,
            });
        }
        ops.push(Op::LoadInput { dst: s, slot: 2 });
        ops.push(Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        });
        ops.push(Op::VecUn {
            op: VecUnOp::Floor,
            count,
            dst: fdst,
            src: dst,
        });
        ops.push(Op::VecUn {
            op: VecUnOp::Fract,
            count,
            dst: frdst,
            src: dst,
        });
        let mut stored = Vec::new();
        for k in 0..u16::from(count) {
            stored.push(dst + k);
            stored.push(fdst + k);
            stored.push(frdst + k);
        }
        for (slot, &src) in stored.iter().enumerate() {
            ops.push(Op::StoreOutput {
                slot: slot as u16,
                src,
            });
        }
        let fast = try_lower(&ops).expect("program lowers");
        let fused = fast
            .iter()
            .find(|op| op.tag() == Tag::VecFmaddFloorFract)
            .expect("VecFmaddFloorFract fuses");
        assert_eq!(fused.imm() & 0x8000 != 0, safe, "{dst} {fdst} {frdst}");
        assert_eq!((fused.imm() >> 8) & 0x7F, u16::from(count));
        assert_parity_masks(ops, 32, Vec::new(), &parity_masks());
    }
}

/// The fused sine hash keeps parity when lanes exceed the polynomial range and take the
/// exact fallback, on full, partial and dead-quad masks.
#[test]
fn sin_mul_fract_matches_wide_outside_the_fast_range() {
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::MulAdd {
            dst: 1,
            a: 0,
            b: 10,
            c: 10,
        },
        Op::Sin { dst: 2, src: 1 },
        Op::Mul {
            dst: 1,
            a: 2,
            b: 10,
        },
        Op::Fract { dst: 2, src: 1 },
        Op::StoreOutput { slot: 0, src: 1 },
        Op::StoreOutput { slot: 1, src: 2 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(tags[1], Tag::MulAddUnaryMulFract, "{tags:?}");
    assert_parity_masks(ops, 16, vec![(10, 70_000.0)], &parity_masks());
}

/// Inputs with negative, signed-zero, subnormal, huge and NaN lanes, so the derivative ops
/// are compared on every IEEE edge the wide interpreter sees.
fn derivative_inputs() -> Vec<Lane16> {
    let specials = [
        -1.5f32,
        2.25,
        -0.0,
        0.0,
        f32::NAN,
        3.5,
        -7.25,
        1.0,
        -f32::MIN_POSITIVE,
        f32::MIN_POSITIVE,
        1e30,
        -1e30,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.5,
        -0.5,
    ];
    let second = [
        0.25f32, -0.75, 1.5, -2.0, -3.25, 4.0, -5.5, 6.75, -7.0, 8.0, -9.0, 10.0, -11.0, 12.0,
        -13.0, 14.0,
    ];
    vec![
        Lane16::from_array(specials),
        Lane16::from_array(second),
        test_inputs()[2],
    ]
}

/// Runs a raw shader (fast stream rebuilt by `sync_fast`) and its compacted twin against a
/// wide copy past the register cap, asserting bit-exact outputs and masks at one `deriv_scale`.
fn assert_raw_parity_masks(
    ops: Vec<Op>,
    num_regs: usize,
    consts: Vec<(u16, f32)>,
    masks: &[Lane16],
    deriv_scale: f32,
) {
    let fast_shader = compiled(ops.clone(), num_regs, consts.clone());
    let mut compacted_shader = compiled(ops.clone(), num_regs, consts.clone());
    compacted_shader.compact_for_program();
    assert!(
        compacted_shader.fast_ops.is_some(),
        "derivative program compacts"
    );
    assert!(
        compacted_shader.uses_explicit_derivatives(),
        "derivative flag survives compaction"
    );
    let wide_shader = compiled(ops, 300, consts);
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5)),
        frag_coord_y: Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5)),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::splat_f32(1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let inputs = derivative_inputs();
    for &active in masks {
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_wide = ShaderVm::new();
        vm_wide.set_deriv_scale(deriv_scale);
        vm_wide.init_draw(&wide_shader, &[], &NullSampler);
        let mw = vm_wide.exec_fragment(
            &wide_shader,
            &[],
            &NullSampler,
            &builtins,
            &inputs,
            active,
            &mut out_wide,
        );
        for (label, shader) in [("raw", &fast_shader), ("compacted", &compacted_shader)] {
            let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm_fast = ShaderVm::new();
            vm_fast.set_deriv_scale(deriv_scale);
            vm_fast.init_draw(shader, &[], &NullSampler);
            let mf = vm_fast.exec_fragment(
                shader,
                &[],
                &NullSampler,
                &builtins,
                &inputs,
                active,
                &mut out_fast,
            );
            assert_eq!(
                mf.to_array().map(f32::to_bits),
                mw.to_array().map(f32::to_bits),
                "{label}"
            );
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4 {
                    assert_eq!(
                        out_fast[slot][lane].to_array().map(f32::to_bits),
                        out_wide[slot][lane].to_array().map(f32::to_bits),
                        "{label} slot {slot} lane {lane} scale {deriv_scale}"
                    );
                }
            }
        }
    }
}

/// `DfDx`/`DfDy`/`Fwidth` encode as one packed `Deriv` op that matches the wide interpreter
/// for full, partial and dead-quad masks, aliased `dst == src`, IEEE edge lanes and both
/// derivative scales, and still lower and compact while reporting explicit derivatives.
#[test]
fn derivative_ops_match_the_wide_stream() {
    for op in [
        Op::DfDx { dst: 1, src: 0 },
        Op::DfDy { dst: 1, src: 0 },
        Op::Fwidth { dst: 1, src: 0 },
    ] {
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            op,
            Op::StoreOutput { slot: 0, src: 1 },
        ];
        let fast = try_lower(&ops).expect("derivative lowers into the packed stream");
        assert_eq!(fast[1].tag(), Tag::Deriv);
        let mut packed = Vec::new();
        assert!(compile(&ops, &mut packed), "{op:?} encodes");
        assert_eq!(packed.as_slice(), &*fast, "compile and try_lower agree");
        assert!(fast.iter().all(|o| o.tag() != Tag::RareMath));
        assert_raw_parity_masks(ops.clone(), 4, Vec::new(), &parity_masks(), 1.0);
        assert_raw_parity_masks(ops.clone(), 4, Vec::new(), &parity_masks(), 0.5);

        // Aliased `dst == src` reads the old lane values before storing the derivative.
        ops[1] = match op {
            Op::DfDx { .. } => Op::DfDx { dst: 0, src: 0 },
            Op::DfDy { .. } => Op::DfDy { dst: 0, src: 0 },
            _ => Op::Fwidth { dst: 0, src: 0 },
        };
        ops[2] = Op::StoreOutput { slot: 0, src: 0 };
        let mut compacted = compiled(ops.clone(), 4, Vec::new());
        compacted.compact_for_program();
        assert!(compacted.fast_ops.is_some(), "{op:?} aliased compacts");
        assert!(
            compacted.uses_explicit_derivatives(),
            "{op:?} aliased keeps the flag"
        );
        let mut packed = Vec::new();
        assert!(compile(&ops, &mut packed), "{op:?} aliased encodes");
        assert_raw_parity_masks(ops, 4, Vec::new(), &parity_masks(), 1.0);
    }

    // A vec2 derivative shader (two scalar ops per call) and a derivative next to a fusible
    // pair: `try_lower` fuses the `Mul`/`Fract` pair and keeps all three `Deriv` ops.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::DfDx { dst: 2, src: 0 },
        Op::DfDy { dst: 3, src: 1 },
        Op::Fwidth { dst: 4, src: 0 },
        Op::Mul { dst: 5, a: 0, b: 1 },
        Op::Fract { dst: 6, src: 5 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
        Op::StoreOutput { slot: 2, src: 4 },
        Op::StoreOutput { slot: 3, src: 6 },
    ];
    let fast = try_lower(&ops).expect("vec2 derivative program lowers");
    let mut packed = Vec::new();
    assert!(
        compile(&ops, &mut packed),
        "vec2 derivative program encodes"
    );
    assert_eq!(packed.as_slice(), &*fast, "compile and try_lower agree");
    assert_eq!(fast.iter().filter(|o| o.tag() == Tag::Deriv).count(), 3);
    assert_eq!(fast.iter().filter(|o| o.tag() == Tag::MulFract).count(), 1);
    let mut compacted = compiled(ops.clone(), 8, Vec::new());
    compacted.compact_for_program();
    assert!(
        compacted.fast_ops.is_some(),
        "vec2 derivative program compacts"
    );
    assert!(
        compacted.uses_explicit_derivatives(),
        "vec2 derivative flag survives compaction"
    );
    assert_raw_parity_masks(ops, 8, Vec::new(), &parity_masks(), 1.0);
    assert_raw_parity_masks(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::DfDx { dst: 2, src: 0 },
            Op::DfDy { dst: 3, src: 1 },
            Op::Fwidth { dst: 4, src: 0 },
            Op::Mul { dst: 5, a: 0, b: 1 },
            Op::Fract { dst: 6, src: 5 },
            Op::StoreOutput { slot: 0, src: 2 },
            Op::StoreOutput { slot: 1, src: 3 },
            Op::StoreOutput { slot: 2, src: 4 },
            Op::StoreOutput { slot: 3, src: 6 },
        ],
        8,
        Vec::new(),
        &parity_masks(),
        0.5,
    );
}

/// `Mul` + `MulAdd` + `Sqrt` fuses only when the root overwrites the multiply destination and
/// reads the multiply-add destination without aliasing its inputs.
#[test]
fn sqrt_mul_mul_add_fusion_matches_the_wide_stream() {
    let fused = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mul { dst: 2, a: 0, b: 0 },
        Op::MulAdd {
            dst: 3,
            a: 1,
            b: 1,
            c: 2,
        },
        Op::Sqrt { dst: 2, src: 3 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&fused);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::SqrtMulMulAdd,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity_masks(fused, 8, Vec::new(), &parity_masks());

    for muladd in [(2u16, 1u16, 2u16), (1, 2, 2)] {
        let aliased = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::Mul { dst: 2, a: 0, b: 0 },
            Op::MulAdd {
                dst: 3,
                a: muladd.0,
                b: muladd.1,
                c: muladd.2,
            },
            Op::Sqrt { dst: 2, src: 3 },
            Op::StoreOutput { slot: 0, src: 2 },
            Op::StoreOutput { slot: 1, src: 3 },
        ];
        let (tags, _) = lowered_tags(&aliased);
        assert!(!tags.contains(&Tag::SqrtMulMulAdd), "{tags:?}");
        assert_parity_masks(aliased, 8, Vec::new(), &parity_masks());
    }
}

/// `fwidth` + `max` fuses for the left-operand form only and keeps the derivative flag.
#[test]
fn fwidth_max_fusion_matches_the_wide_stream() {
    let fused = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::Fwidth { dst: 1, src: 0 },
        Op::Max { dst: 3, a: 1, b: 2 },
        Op::StoreOutput { slot: 0, src: 1 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&fused);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::Deriv,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    let mut compacted = compiled(fused.clone(), 8, Vec::new());
    compacted.compact_for_program();
    assert!(
        compacted.uses_explicit_derivatives(),
        "fused derivative keeps the flag"
    );
    assert_parity_masks(fused, 8, Vec::new(), &parity_masks());

    let in_place = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::Fwidth { dst: 1, src: 0 },
        Op::Max { dst: 1, a: 1, b: 2 },
        Op::StoreOutput { slot: 0, src: 1 },
    ];
    assert_parity_masks(in_place, 8, Vec::new(), &parity_masks());

    let same = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Fwidth { dst: 1, src: 0 },
        Op::Max { dst: 3, a: 1, b: 1 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    assert_parity_masks(same, 8, Vec::new(), &parity_masks());

    let reversed = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::Fwidth { dst: 1, src: 0 },
        Op::Max { dst: 3, a: 2, b: 1 },
        Op::StoreOutput { slot: 0, src: 1 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&reversed);
    assert_eq!(tags[2..4], [Tag::Deriv, Tag::Max], "{tags:?}");
    assert_parity_masks(reversed, 8, Vec::new(), &parity_masks());

    let dx = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::DfDx { dst: 1, src: 0 },
        Op::Max { dst: 3, a: 1, b: 2 },
        Op::StoreOutput { slot: 0, src: 1 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&dx);
    assert_eq!(tags[2..4], [Tag::Deriv, Tag::Max], "{tags:?}");
    assert_parity_masks(dx, 8, Vec::new(), &parity_masks());
}

/// Deterministic sampler whose RGB varies with `u`/`v`, so `SPRITE_FS` parity covers the
/// texture read alongside `fwidth`, `sin` and the alpha blend.
struct GradientSampler;

impl crate::shader::ir::TextureSampler for GradientSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let half = Lane4::splat_f32(0.5);
        [
            u.mul(half).add(half),
            v.mul(half).add(half),
            u.mul(v).add(half),
            Lane4::splat_f32(1.0),
        ]
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, _lod: Lane4) -> [Lane4; 4] {
        self.sample_2d(sampler, u, v)
    }

    fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
        [Lane4::zero(); 4]
    }

    fn texel_fetch_2d(&self, _sampler: u8, _x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
        [Lane4::zero(); 4]
    }

    fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
        (1.0, 1.0)
    }

    fn sample_2d_shadow_16(
        &self,
        _slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        let lit = u.add(*v).lt(*ref_z);
        Lane16::select(lit, Lane16::splat_f32(1.0), Lane16::splat_f32(0.0)).and(*active)
    }
}

/// The exact `webgl.sprite-batch` shader compacts into a fused packed stream (with `Tag::Deriv`
/// for `fwidth`) that the VM runs directly, matching the wide interpreter bit for bit on
/// full, partial and dead-quad masks and both derivative scales.
#[test]
fn sprite_batch_shader_compiles_to_fast_op_and_matches_wide_vm() {
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;
    const SPRITE_VS: &str = r#"attribute vec2 aPos;
attribute vec2 aUv;
attribute vec4 aColor;
varying vec2 vUv;
varying vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;
    const SPRITE_FS: &str = r#"#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec2 vUv;
varying vec4 vColor;
uniform sampler2D uSprite;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float r = length(p);
  float edge = max(fwidth(r), 0.001);
  float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
  vec4 tex = texture2D(uSprite, vUv);
  float glow = 0.8 + 0.2 * sin(gl_FragCoord.x * 0.05 + gl_FragCoord.y * 0.04);
  vec3 col = vColor.rgb * tex.rgb * glow;
  gl_FragColor = vec4(col, vColor.a) * alpha;
}"#;
    let prog = compile_and_link(
        SPRITE_VS,
        SPRITE_FS,
        GlApi::WebGl1,
        &[("aPos".into(), 0), ("aUv".into(), 1), ("aColor".into(), 2)],
    )
    .expect("SPRITE_FS compiles and links");
    assert!(prog.fs.uses_explicit_derivatives(), "fwidth is detected");
    assert!(prog.fs.reflection.needs_quad_neighbours);

    let mut fast = prog.fs.clone();
    fast.compact_for_program();
    assert!(fast.ops.is_empty(), "compaction empties the wide stream");
    let packed = fast
        .fast_ops
        .as_deref()
        .expect("derivatives compact into fast ops");
    assert!(
        fast.uses_explicit_derivatives(),
        "reflection flag survives compaction"
    );
    assert_eq!(
        packed.len(),
        16,
        "the scalar chain and Mul/MulAdd pairs fuse"
    );
    assert_eq!(packed.iter().filter(|o| o.tag() == Tag::Deriv).count(), 1);
    assert!(packed.iter().any(|o| o.tag() == Tag::SqrtMulMulAdd));
    assert!(packed.iter().any(|o| o.tag() == Tag::MulAddUnary));
    assert!(packed.iter().any(|o| o.tag() == Tag::SubDivClamp));
    assert!(packed.iter().any(|o| o.tag() == Tag::VecBinSMulSub));
    assert!(packed.iter().any(|o| o.tag() == Tag::VecBinSMulMul));
    assert!(!packed
        .iter()
        .any(|o| matches!(o.tag(), Tag::Slow | Tag::RareMath | Tag::Sample)));
    let tags: Vec<u8> = packed.iter().map(|o| o.tag()).collect();
    assert_eq!(
        tags,
        vec![
            Tag::VecLoadInput,
            Tag::VecLoadInput,
            Tag::LoadBuiltin,
            Tag::LoadBuiltin,
            Tag::VecBinSMulSub,
            Tag::SqrtMulMulAdd,
            Tag::Deriv,
            Tag::SubDivClamp,
            Tag::Sample2D,
            Tag::Mul,
            Tag::MulAddUnary,
            Tag::MulAdd,
            Tag::VecBin,
            Tag::VecBinSMulMul,
            Tag::Mul,
            Tag::ReturnVec4,
        ]
    );

    let mut wide = prog.fs;
    wide.num_regs = 300;
    let inputs: Vec<Lane16> = (0..usize::from(prog.total_varying_slots))
        .map(|slot| {
            Lane16::from_array(core::array::from_fn(|i| {
                ((i * 5 + slot * 7) % 19) as f32 / 19.0
            }))
        })
        .collect();
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5)),
        frag_coord_y: Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5)),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::splat_f32(1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let sampler = GradientSampler;
    for deriv_scale in [1.0f32, 0.5] {
        for &active in &parity_masks() {
            let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm_fast = ShaderVm::new();
            let mut vm_wide = ShaderVm::new();
            vm_fast.set_deriv_scale(deriv_scale);
            vm_wide.set_deriv_scale(deriv_scale);
            vm_fast.init_draw(&fast, &[], &sampler);
            vm_wide.init_draw(&wide, &[], &sampler);
            assert!(
                fast.fast_ops.is_some(),
                "SPRITE_FS runs its compacted stream"
            );
            assert_eq!(fast.fast_ops.as_ref().unwrap().len(), 16);
            let mf = vm_fast.exec_fragment(
                &fast,
                &[],
                &sampler,
                &builtins,
                &inputs,
                active,
                &mut out_fast,
            );
            let mw = vm_wide.exec_fragment(
                &wide,
                &[],
                &sampler,
                &builtins,
                &inputs,
                active,
                &mut out_wide,
            );
            assert_eq!(
                mf.to_array().map(f32::to_bits),
                mw.to_array().map(f32::to_bits),
                "scale {deriv_scale}"
            );
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4 {
                    assert_eq!(
                        out_fast[slot][lane].to_array().map(f32::to_bits),
                        out_wide[slot][lane].to_array().map(f32::to_bits),
                        "slot {slot} lane {lane} scale {deriv_scale}"
                    );
                }
            }
        }
    }
}

/// Unrolled vector lanes match the wide stream for counts up to four, and counts above four
/// fall back to the wide body without changing results.
#[test]
fn vector_ops_cover_unrolled_counts_and_large_fallbacks() {
    use crate::shader::ir::{VecBinOp, VecUnOp};
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecLoadInput {
            dst: 3,
            slot: 0,
            count: 3,
        },
        Op::VecLoadInput {
            dst: 6,
            slot: 0,
            count: 5,
        },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 5,
            dst: 11,
            a: 3,
            b: 6,
        },
        Op::VecBinS {
            op: VecBinOp::SubR,
            count: 5,
            dst: 16,
            a: 11,
            s: 0,
        },
        Op::VecUn {
            op: VecUnOp::Floor,
            count: 5,
            dst: 21,
            src: 16,
        },
        Op::VecUn {
            op: VecUnOp::Fract,
            count: 5,
            dst: 26,
            src: 16,
        },
        Op::VecUn {
            op: VecUnOp::Sqrt,
            count: 5,
            dst: 31,
            src: 11,
        },
        Op::StoreOutput { slot: 0, src: 21 },
        Op::StoreOutput { slot: 1, src: 22 },
        Op::StoreOutput { slot: 2, src: 26 },
        Op::StoreOutput { slot: 3, src: 31 },
    ];
    assert_parity_masks(ops, 40, Vec::new(), &parity_masks());
}

/// `sin_lane16_fast` stays bit-exact with `Lane16::sin` across the fast-range boundary and the
/// cold per-quad fallback.
#[test]
fn sin_lane16_fast_matches_lane16_sin_across_range() {
    let v = Lane16::from_array([
        0.0,
        -0.0,
        1.0,
        -1.0,
        core::f32::consts::PI,
        -core::f32::consts::PI,
        65_536.0,
        -65_536.0,
        65_536.5,
        -65_537.0,
        1.0e6,
        -1.0e6,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.25,
    ]);
    let fast = sin_lane16_fast(v);
    let exact = v.sin();
    assert_eq!(
        fast.to_array().map(f32::to_bits),
        exact.to_array().map(f32::to_bits)
    );
}

/// The packed streams of the suite's looped and hash-heavy shaders stay bit-exact to their
/// wide streams on full, partial and dead-quad masks.
#[test]
fn hot_suite_shaders_match_the_wide_stream() {
    use crate::shader::ir::GlApi;
    use crate::shader::compile_and_link;
    const VS: &str = r#"attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;
    const MANDEL_FS: &str = r#"precision highp float;
varying vec2 vUv;
void main() {
  vec2 c = (vUv - 0.5) * vec2(2.8, 2.1) + vec2(-0.25, 0.0);
  vec2 z = vec2(0.0, 0.0);
  float iter = 0.0;
  for (int i = 0; i < 32; i++) {
    if (dot(z, z) > 4.0) break;
    z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c;
    iter += 1.0;
  }
  vec3 col;
  if (iter < 32.0) {
    float t = iter / 32.0;
    col = vec3(0.1 + 0.9 * t, 0.2 + 0.5 * sin(t * 12.0), 0.9 - 0.8 * t);
  } else {
    col = vec3(0.02, 0.02, 0.04);
  }
  gl_FragColor = vec4(col, 1.0);
}"#;
    const NOISE_FS: &str = r#"precision highp float;
varying vec2 vUv;
float hash(vec2 p) {
  return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}
float valueNoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  float a = hash(i);
  float b = hash(i + vec2(1.0, 0.0));
  float c = hash(i + vec2(0.0, 1.0));
  float d = hash(i + vec2(1.0, 1.0));
  return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
void main() {
  vec2 p = vUv * 4.0;
  float sum = 0.0;
  float norm = 0.0;
  float amp = 0.5;
  for (int i = 0; i < 4; i++) {
    sum += amp * valueNoise(p);
    norm += amp;
    p = p * 2.0 + vec2(1.7, 9.2);
    amp *= 0.5;
  }
  float n = sum / norm;
  vec3 col = mix(vec3(0.05, 0.15, 0.35), vec3(0.95, 0.85, 0.55), n);
  gl_FragColor = vec4(col, 1.0);
}"#;
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    for (fs, expect_chain) in [(MANDEL_FS, true), (NOISE_FS, false)] {
        let prog = compile_and_link(VS, fs, GlApi::WebGl1, &[("aPos".into(), 0)])
            .expect("compile_and_link");
        let wide = prog.fs.clone();
        let mut fast = prog.fs;
        fast.compact_for_program();
        let packed = fast
            .fast_ops
            .as_deref()
            .expect("shader lowers to packed ops");
        assert_eq!(
            packed
                .iter()
                .any(|op| op.tag() == Tag::SubMulMaskedAddChain),
            expect_chain,
            "Mandelbrot keeps its fused inner-loop chain"
        );
        assert_eq!(
            packed.iter().any(|op| op.tag() == Tag::LoopEscapeChain),
            expect_chain,
            "Mandelbrot fuses its integer loop into LoopEscapeChain"
        );
        let inputs: Vec<Lane16> = (0..prog.total_varying_slots as usize)
            .map(|slot| {
                Lane16::from_array(core::array::from_fn(|i| {
                    ((i * 7 + slot * 3) % 23) as f32 / 23.0 - 0.5
                }))
            })
            .collect();
        for active in parity_masks() {
            let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm_fast = ShaderVm::new();
            let mut vm_wide = ShaderVm::new();
            vm_fast.init_draw(&fast, &[], &NullSampler);
            vm_wide.init_draw(&wide, &[], &NullSampler);
            let mf = vm_fast.exec_fragment(
                &fast,
                &[],
                &NullSampler,
                &builtins,
                &inputs,
                active,
                &mut out_fast,
            );
            let mw = vm_wide.exec_fragment(
                &wide,
                &[],
                &NullSampler,
                &builtins,
                &inputs,
                active,
                &mut out_wide,
            );
            assert_eq!(
                mf.to_array().map(f32::to_bits),
                mw.to_array().map(f32::to_bits)
            );
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4 {
                    assert_eq!(
                        out_fast[slot][lane].to_array().map(f32::to_bits),
                        out_wide[slot][lane].to_array().map(f32::to_bits),
                        "slot {slot} lane {lane}"
                    );
                }
            }
        }
    }
}

/// A loop condition with side effects (`while (++k < 5)`) must keep its `cond_gate` so lanes
/// that already hit `break` do not keep mutating `k` on later iterations.
#[test]
fn side_effect_loop_condition_keeps_cond_gate() {
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;
    const VS: &str = r#"#version 300 es
in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;
    const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
out vec4 fragColor;
void main() {
  int k = 0;
  float acc = 0.0;
  while (++k < 6) {
    acc += 1.0;
    if (vUv.x < 0.0 && k == 2) break;
  }
  fragColor = vec4(float(k) / 8.0, acc / 8.0, 0.0, 1.0);
}"#;
    let prog =
        compile_and_link(VS, FS, GlApi::WebGl2, &[("aPos".into(), 0)]).expect("compile_and_link");
    let wide = prog.fs.clone();
    let mut fast = prog.fs;
    fast.compact_for_program();
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let inputs: Vec<Lane16> = (0..prog.total_varying_slots as usize)
        .map(|slot| {
            Lane16::from_array(core::array::from_fn(|i| {
                if slot == 0 {
                    if i % 2 == 0 {
                        -0.5
                    } else {
                        0.5
                    }
                } else {
                    0.0
                }
            }))
        })
        .collect();
    for active in parity_masks() {
        let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_fast = ShaderVm::new();
        let mut vm_wide = ShaderVm::new();
        vm_fast.init_draw(&fast, &[], &NullSampler);
        vm_wide.init_draw(&wide, &[], &NullSampler);
        let mf = vm_fast.exec_fragment(
            &fast,
            &[],
            &NullSampler,
            &builtins,
            &inputs,
            active,
            &mut out_fast,
        );
        let mw = vm_wide.exec_fragment(
            &wide,
            &[],
            &NullSampler,
            &builtins,
            &inputs,
            active,
            &mut out_wide,
        );
        assert_eq!(
            mf.to_array().map(f32::to_bits),
            mw.to_array().map(f32::to_bits)
        );
        let active_bits = active.to_array().map(f32::to_bits);
        let r_fast = out_fast[0][0].to_array();
        let g_fast = out_fast[0][1].to_array();
        let r_wide = out_wide[0][0].to_array();
        let g_wide = out_wide[0][1].to_array();
        for lane in 0..16 {
            assert_eq!(r_fast[lane].to_bits(), r_wide[lane].to_bits());
            assert_eq!(g_fast[lane].to_bits(), g_wide[lane].to_bits());
            if active_bits[lane] != 0 {
                // Even lanes break at k == 2 (acc == 2); odd lanes exit when ++k == 6 (acc == 5).
                let expected_k = if lane % 2 == 0 { 2.0 / 8.0 } else { 6.0 / 8.0 };
                let expected_acc = if lane % 2 == 0 { 2.0 / 8.0 } else { 5.0 / 8.0 };
                assert_eq!(r_fast[lane], expected_k, "lane {lane} k");
                assert_eq!(g_fast[lane], expected_acc, "lane {lane} acc");
            }
        }
    }
}

/// The hash sine chain stays bit-exact to the wide stream when its input falls outside the
/// polynomial range, exercising the outlined exact-sine fallbacks.
#[test]
fn hash_sin_chain_slow_range_matches_the_wide_stream() {
    use crate::shader::ir::GlApi;
    use crate::shader::compile_and_link;
    const VS: &str = r#"attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;
    const FS: &str = r#"precision highp float;
varying vec2 vUv;
float hash(vec2 p) {
  return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}
float valueNoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  float a = hash(i);
  float b = hash(i + vec2(1.0, 0.0));
  float c = hash(i + vec2(0.0, 1.0));
  float d = hash(i + vec2(1.0, 1.0));
  return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
void main() {
  vec2 p = vUv * 4.0;
  float sum = 0.0;
  float norm = 0.0;
  float amp = 0.5;
  for (int i = 0; i < 4; i++) {
    sum += amp * valueNoise(p);
    norm += amp;
    p = p * 2.0 + vec2(1.7, 9.2);
    amp *= 0.5;
  }
  float n = sum / norm;
  vec3 col = mix(vec3(0.05, 0.15, 0.35), vec3(0.95, 0.85, 0.55), n);
  gl_FragColor = vec4(col, 1.0);
}"#;
    let prog =
        compile_and_link(VS, FS, GlApi::WebGl1, &[("aPos".into(), 0)]).expect("compile_and_link");
    let wide = prog.fs.clone();
    let mut fast = prog.fs;
    fast.compact_for_program();
    let packed = fast
        .fast_ops
        .as_deref()
        .expect("shader lowers to packed ops");
    assert!(packed.iter().any(|o| o.tag() == Tag::ScalarSinChain));
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let inputs: Vec<Lane16> = (0..usize::from(prog.total_varying_slots))
        .map(|slot| {
            Lane16::from_array(core::array::from_fn(|i| {
                ((i * 5 + slot * 3) % 19) as f32 + 1000.0
            }))
        })
        .collect();
    for active in parity_masks() {
        let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_fast = ShaderVm::new();
        let mut vm_wide = ShaderVm::new();
        vm_fast.init_draw(&fast, &[], &NullSampler);
        vm_wide.init_draw(&wide, &[], &NullSampler);
        let mf = vm_fast.exec_fragment(
            &fast,
            &[],
            &NullSampler,
            &builtins,
            &inputs,
            active,
            &mut out_fast,
        );
        let mw = vm_wide.exec_fragment(
            &wide,
            &[],
            &NullSampler,
            &builtins,
            &inputs,
            active,
            &mut out_wide,
        );
        assert_eq!(
            mf.to_array().map(f32::to_bits),
            mw.to_array().map(f32::to_bits)
        );
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4 {
                assert_eq!(
                    out_fast[slot][lane].to_array().map(f32::to_bits),
                    out_wide[slot][lane].to_array().map(f32::to_bits),
                    "slot {slot} lane {lane}"
                );
            }
        }
    }
}

/// The exact `webgl.shadow-pcf` fragment shader compacts with direct shadow sampling and
/// fused `VecBinS` multiply-add pairs, matching the wide interpreter on every mask.
#[test]
fn shadow_shader_compacts_and_matches_wide_vm() {
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;
    const SHADOW_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec4 vShadowCoord;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}"#;
    const SHADOW_FS: &str = r#"#version 300 es
precision highp float;
in vec4 vShadowCoord;
in vec3 vWorld;
uniform highp sampler2DShadow uShadow;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  proj.z -= 0.003;
  float lit = texture(uShadow, vec3(proj.xy, proj.z));
  float shade = 0.3 + 0.7 * lit;
  vec3 col = uBaseColor * shade + vec3(0.02, 0.02, 0.03);
  fragColor = vec4(col, 1.0);
}"#;
    let prog = compile_and_link(SHADOW_VS, SHADOW_FS, GlApi::WebGl2, &[("aPos".into(), 0)])
        .expect("SHADOW_FS compiles and links");
    let mut fast = prog.fs.clone();
    fast.compact_for_program();
    let packed = fast.fast_ops.as_deref().expect("shadow compacts");
    assert!(packed.iter().any(|o| o.tag() == Tag::Sample2DShadow));
    assert_eq!(
        packed
            .iter()
            .filter(|o| o.tag() == Tag::VecBinSMulAddS)
            .count(),
        2
    );
    assert!(!packed
        .iter()
        .any(|o| matches!(o.tag(), Tag::Slow | Tag::Sample)));
    let mut wide = prog.fs;
    wide.num_regs = 300;
    let inputs: Vec<Lane16> = (0..usize::from(prog.total_varying_slots))
        .map(|slot| {
            Lane16::from_array(core::array::from_fn(|i| {
                ((i * 3 + slot * 5) % 17) as f32 / 17.0 - 0.25
            }))
        })
        .collect();
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let sampler = GradientSampler;
    for &active in &parity_masks() {
        let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_fast = ShaderVm::new();
        let mut vm_wide = ShaderVm::new();
        vm_fast.init_draw(&fast, &[], &sampler);
        vm_wide.init_draw(&wide, &[], &sampler);
        let mf = vm_fast.exec_fragment(
            &fast,
            &[],
            &sampler,
            &builtins,
            &inputs,
            active,
            &mut out_fast,
        );
        let mw = vm_wide.exec_fragment(
            &wide,
            &[],
            &sampler,
            &builtins,
            &inputs,
            active,
            &mut out_wide,
        );
        assert_eq!(
            mf.to_array().map(f32::to_bits),
            mw.to_array().map(f32::to_bits)
        );
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4 {
                assert_eq!(
                    out_fast[slot][lane].to_array().map(f32::to_bits),
                    out_wide[slot][lane].to_array().map(f32::to_bits),
                    "slot {slot} lane {lane}"
                );
            }
        }
    }
}

/// The exact `webgl.bump-pbr` fragment shader compacts with `VecBin + Norm3` chains and
/// matches the wide interpreter on every mask.
#[test]
fn bump_pbr_shader_compacts_with_vec_bin_norm3_and_matches_wide_vm() {
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;
    const BUMP_VS: &str = r#"precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec3 aTangent;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
void main() {
  vNormal = normalize(uNormalMat * aNormal);
  vTangent = normalize(uNormalMat * aTangent);
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vUv = aUv * 2.0;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;
    const BUMP_FS: &str = r#"precision highp float;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
void main() {
  vec3 N = normalize(vNormal);
  vec3 T = normalize(vTangent - N * dot(N, vTangent));
  vec3 B = cross(N, T);
  vec3 nt = texture2D(uNormalMap, vUv).xyz * 2.0 - 1.0;
  vec3 Np = normalize(T * nt.x + B * nt.y + N * nt.z);
  vec3 albedo = texture2D(uAlbedo, vUv).rgb;
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(Np, L), 0.0);
  float spec = pow(max(dot(Np, H), 0.0), 64.0);
  vec3 col = albedo * (0.15 + 0.85 * diff) + vec3(1.0, 0.95, 0.85) * spec * 0.9;
  gl_FragColor = vec4(col, 1.0);
}"#;
    let prog = compile_and_link(
        BUMP_VS,
        BUMP_FS,
        GlApi::WebGl2,
        &[
            ("aPos".into(), 0),
            ("aNormal".into(), 1),
            ("aTangent".into(), 2),
            ("aUv".into(), 3),
        ],
    )
    .expect("BUMP_FS compiles and links");
    let mut fast = prog.fs.clone();
    fast.compact_for_program();
    let packed = fast.fast_ops.as_deref().expect("bump compacts");
    assert_eq!(
        packed
            .iter()
            .filter(|o| o.tag() == Tag::VecBinNorm3)
            .count(),
        4
    );
    assert_eq!(packed.iter().filter(|o| o.tag() == Tag::Dot3Max).count(), 2);
    assert!(!packed.iter().any(|o| o.tag() == Tag::Slow));
    let mut wide = prog.fs;
    wide.num_regs = 300;
    let inputs: Vec<Lane16> = (0..usize::from(prog.total_varying_slots))
        .map(|slot| {
            Lane16::from_array(core::array::from_fn(|i| {
                ((i * 5 + slot * 3) % 19) as f32 / 19.0 - 0.5
            }))
        })
        .collect();
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let sampler = GradientSampler;
    for &active in &parity_masks() {
        let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_fast = ShaderVm::new();
        let mut vm_wide = ShaderVm::new();
        vm_fast.init_draw(&fast, &[], &sampler);
        vm_wide.init_draw(&wide, &[], &sampler);
        let mf = vm_fast.exec_fragment(
            &fast,
            &[],
            &sampler,
            &builtins,
            &inputs,
            active,
            &mut out_fast,
        );
        let mw = vm_wide.exec_fragment(
            &wide,
            &[],
            &sampler,
            &builtins,
            &inputs,
            active,
            &mut out_wide,
        );
        assert_eq!(
            mf.to_array().map(f32::to_bits),
            mw.to_array().map(f32::to_bits)
        );
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4 {
                assert_eq!(
                    out_fast[slot][lane].to_array().map(f32::to_bits),
                    out_wide[slot][lane].to_array().map(f32::to_bits),
                    "slot {slot} lane {lane}"
                );
            }
        }
    }
}

/// New fusion pairs and chains lower only on their exact shapes and keep bit-exact parity
/// with the wide stream across full, partial and dead-quad masks.
#[test]
fn new_chain_and_pair_fusions_match_the_wide_stream() {
    use crate::shader::ir::VecBinOp;
    let load_store = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::StoreOutput { slot: 0, src: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::StoreOutput { slot: 1, src: 1 },
    ];
    let (tags, _) = lowered_tags(&load_store);
    assert_eq!(
        tags,
        vec![Tag::LoadInputStoreOutput, Tag::LoadInputStoreOutput]
    );
    assert_parity_masks(load_store, 8, Vec::new(), &parity_masks());

    let split_load_store = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let (tags, _) = lowered_tags(&split_load_store);
    assert!(!tags.contains(&Tag::LoadInputStoreOutput), "{tags:?}");
    assert_parity_masks(split_load_store, 8, Vec::new(), &parity_masks());

    let load_return = vec![
        Op::VecLoadInput {
            dst: 0,
            slot: 0,
            count: 4,
        },
        Op::ReturnVec4 { src: 0 },
    ];
    let (tags, _) = lowered_tags(&load_return);
    assert_eq!(tags, vec![Tag::VecLoadInputReturnVec4]);
    assert_parity_masks(load_return, 8, Vec::new(), &parity_masks());

    let load_store_return = vec![
        Op::VecLoadInput {
            dst: 0,
            slot: 0,
            count: 4,
        },
        Op::LoadInput { dst: 4, slot: 1 },
        Op::StoreOutput { slot: 1, src: 4 },
        Op::ReturnVec4 { src: 0 },
    ];
    let (tags, _) = lowered_tags(&load_store_return);
    assert_eq!(tags, vec![Tag::VecLoadInputReturnVec4]);
    assert_parity_masks(load_store_return, 8, Vec::new(), &parity_masks());

    let load_depth_return = vec![
        Op::VecLoadInput {
            dst: 0,
            slot: 0,
            count: 4,
        },
        Op::LoadInput { dst: 4, slot: 1 },
        Op::StoreOutput { slot: 16, src: 4 },
        Op::ReturnVec4 { src: 0 },
    ];
    let (tags, _) = lowered_tags(&load_depth_return);
    assert_eq!(tags, vec![Tag::VecLoadInputReturnVec4]);
    assert_parity_masks(load_depth_return, 8, Vec::new(), &parity_masks());

    let load_store_return_split = vec![
        Op::VecLoadInput {
            dst: 0,
            slot: 0,
            count: 4,
        },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::StoreOutput { slot: 1, src: 2 },
        Op::ReturnVec4 { src: 0 },
    ];
    let (tags, _) = lowered_tags(&load_store_return_split);
    assert!(!tags.contains(&Tag::VecLoadInputReturnVec4), "{tags:?}");
    assert_parity_masks(load_store_return_split, 8, Vec::new(), &parity_masks());

    let mul_add_s = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 2,
            dst: 3,
            a: 0,
            s: 1,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count: 2,
            dst: 3,
            a: 3,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&mul_add_s);
    assert!(tags.contains(&Tag::VecBinSMulAddS), "{tags:?}");
    assert_parity_masks(mul_add_s, 8, Vec::new(), &parity_masks());

    let mul_add_s_alias = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 2,
            dst: 3,
            a: 0,
            s: 1,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count: 2,
            dst: 5,
            a: 3,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 5 },
        Op::StoreOutput { slot: 2, src: 6 },
    ];
    let (tags, _) = lowered_tags(&mul_add_s_alias);
    assert!(tags.contains(&Tag::VecBinSMulAddS), "{tags:?}");
    assert_parity_masks(mul_add_s_alias, 8, Vec::new(), &parity_masks());

    let mul_add_s_split = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 2,
            dst: 3,
            a: 0,
            s: 1,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count: 2,
            dst: 5,
            a: 4,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 5 },
    ];
    let (tags, _) = lowered_tags(&mul_add_s_split);
    assert!(!tags.contains(&Tag::VecBinSMulAddS), "{tags:?}");
    assert_parity_masks(mul_add_s_split, 8, Vec::new(), &parity_masks());

    let mul_chain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mul { dst: 2, a: 0, b: 0 },
        Op::Mul { dst: 3, a: 2, b: 1 },
        Op::Mul { dst: 2, a: 3, b: 3 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&mul_chain);
    assert!(tags.contains(&Tag::MulChain3), "{tags:?}");
    assert_parity_masks(mul_chain, 8, Vec::new(), &parity_masks());

    let mul_chain_split = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mul { dst: 2, a: 0, b: 0 },
        Op::Mul { dst: 3, a: 2, b: 1 },
        Op::Mul { dst: 4, a: 3, b: 0 },
        Op::StoreOutput { slot: 0, src: 4 },
    ];
    let (tags, _) = lowered_tags(&mul_chain_split);
    assert!(!tags.contains(&Tag::MulChain3), "{tags:?}");
    assert_parity_masks(mul_chain_split, 8, Vec::new(), &parity_masks());

    let vec3_norm = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 3,
            a: 0,
            b: 1,
        },
        Op::Sub { dst: 5, a: 0, b: 2 },
        Op::Norm3 { dst: 6, src: 3 },
        Op::StoreOutput { slot: 0, src: 6 },
        Op::StoreOutput { slot: 1, src: 7 },
        Op::StoreOutput { slot: 2, src: 8 },
    ];
    let (tags, _) = lowered_tags(&vec3_norm);
    assert!(tags.contains(&Tag::Vec3SubNorm3), "{tags:?}");
    assert_parity_masks(vec3_norm, 12, Vec::new(), &parity_masks());

    let vec3_norm_s = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBinS {
            op: VecBinOp::SubR,
            count: 2,
            dst: 3,
            a: 0,
            s: 2,
        },
        Op::Sub { dst: 5, a: 0, b: 2 },
        Op::Norm3 { dst: 3, src: 3 },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
        Op::StoreOutput { slot: 2, src: 5 },
    ];
    let (tags, _) = lowered_tags(&vec3_norm_s);
    assert!(tags.contains(&Tag::Vec3SubNorm3), "{tags:?}");
    assert_parity_masks(vec3_norm_s, 12, Vec::new(), &parity_masks());

    let vec3_norm_split = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 3,
            a: 0,
            b: 1,
        },
        Op::Sub { dst: 5, a: 3, b: 2 },
        Op::Norm3 { dst: 6, src: 3 },
        Op::StoreOutput { slot: 0, src: 6 },
    ];
    let (tags, _) = lowered_tags(&vec3_norm_split);
    assert!(!tags.contains(&Tag::Vec3SubNorm3), "{tags:?}");
    assert_parity_masks(vec3_norm_split, 12, Vec::new(), &parity_masks());

    let vec3_norm_source_alias = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 3,
            a: 0,
            b: 4,
        },
        Op::Sub { dst: 5, a: 0, b: 2 },
        Op::Norm3 { dst: 6, src: 3 },
        Op::StoreOutput { slot: 0, src: 6 },
    ];
    let (tags, _) = lowered_tags(&vec3_norm_source_alias);
    assert!(!tags.contains(&Tag::Vec3SubNorm3), "{tags:?}");
    assert_parity_masks(vec3_norm_source_alias, 12, Vec::new(), &parity_masks());

    for op in [VecBinOp::Sub, VecBinOp::Add] {
        let vec3_bin_norm = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::LoadInput { dst: 4, slot: 0 },
            Op::LoadInput { dst: 5, slot: 1 },
            Op::LoadInput { dst: 6, slot: 2 },
            Op::VecBin {
                op,
                count: 3,
                dst: 7,
                a: 0,
                b: 4,
            },
            Op::Norm3 { dst: 10, src: 7 },
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
            Op::StoreOutput { slot: 3, src: 7 },
        ];
        let (tags, _) = lowered_tags(&vec3_bin_norm);
        assert!(tags.contains(&Tag::VecBinNorm3), "{tags:?}");
        assert_parity_masks(vec3_bin_norm, 16, Vec::new(), &parity_masks());
    }

    let vec3_bin_norm_split = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadInput { dst: 4, slot: 0 },
        Op::LoadInput { dst: 5, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 7,
            a: 0,
            b: 4,
        },
        Op::Norm3 { dst: 10, src: 4 },
        Op::StoreOutput { slot: 0, src: 10 },
    ];
    let (tags, _) = lowered_tags(&vec3_bin_norm_split);
    assert!(!tags.contains(&Tag::VecBinNorm3), "{tags:?}");
    assert_parity_masks(vec3_bin_norm_split, 16, Vec::new(), &parity_masks());

    let vec3_bin_norm_alias = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadInput { dst: 4, slot: 0 },
        Op::LoadInput { dst: 5, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::Norm3 { dst: 10, src: 1 },
        Op::StoreOutput { slot: 0, src: 10 },
    ];
    let (tags, _) = lowered_tags(&vec3_bin_norm_alias);
    assert!(!tags.contains(&Tag::VecBinNorm3), "{tags:?}");
    assert_parity_masks(vec3_bin_norm_alias, 16, Vec::new(), &parity_masks());

    let vec3_bin_norm_mul = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadInput { dst: 4, slot: 0 },
        Op::LoadInput { dst: 5, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::VecBin {
            op: VecBinOp::Mul,
            count: 3,
            dst: 7,
            a: 0,
            b: 4,
        },
        Op::Norm3 { dst: 10, src: 7 },
        Op::StoreOutput { slot: 0, src: 10 },
    ];
    let (tags, _) = lowered_tags(&vec3_bin_norm_mul);
    assert!(!tags.contains(&Tag::VecBinNorm3), "{tags:?}");
    assert_parity_masks(vec3_bin_norm_mul, 16, Vec::new(), &parity_masks());

    for (max_a, max_b) in [(6u16, 4u16), (4u16, 6u16)] {
        let dot3_max = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::LoadInput { dst: 3, slot: 0 },
            Op::LoadInput { dst: 4, slot: 1 },
            Op::LoadInput { dst: 5, slot: 2 },
            Op::Dot3 { dst: 6, a: 0, b: 3 },
            Op::Max {
                dst: 7,
                a: max_a,
                b: max_b,
            },
            Op::StoreOutput { slot: 0, src: 7 },
            Op::StoreOutput { slot: 1, src: 6 },
        ];
        let (tags, _) = lowered_tags(&dot3_max);
        assert!(tags.contains(&Tag::Dot3Max), "{tags:?}");
        assert_parity_masks(dot3_max, 12, Vec::new(), &parity_masks());
    }

    let dot3_max_split = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadInput { dst: 3, slot: 0 },
        Op::LoadInput { dst: 4, slot: 1 },
        Op::LoadInput { dst: 5, slot: 2 },
        Op::Dot3 { dst: 6, a: 0, b: 3 },
        Op::Max { dst: 7, a: 4, b: 5 },
        Op::StoreOutput { slot: 0, src: 7 },
    ];
    let (tags, _) = lowered_tags(&dot3_max_split);
    assert!(!tags.contains(&Tag::Dot3Max), "{tags:?}");
    assert_parity_masks(dot3_max_split, 12, Vec::new(), &parity_masks());
}

/// Sampler whose cube, cube-LOD and texture-size results depend on their inputs, so the
/// direct `SampleCube`/`SampleCubeLod`/`TextureSize2D` writes are compared against the
/// wide ops.
struct ProbeSampler;

impl crate::shader::ir::TextureSampler for ProbeSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        [u, v, Lane4::zero(), Lane4::splat_f32(1.0)]
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        let _ = lod;
        self.sample_2d(sampler, u, v)
    }

    fn sample_cube(&self, _sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        [x, y, z, x]
    }

    fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        [x, y, lod, x]
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        let s = f32::from(sampler);
        (lod as f32 + s + 1.0, lod as f32 * 2.0 - s)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        for q in 0..4 {
            if active.0[q].mask_any() {
                let s = Lane4::splat_f32(slot as f32);
                out[0].0[q] = x.0[q].add(s);
                out[1].0[q] = y.0[q].sub(z.0[q]);
                out[2].0[q] = lod.0[q].mul(s);
                out[3].0[q] = x.0[q].add(lod.0[q]);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        for q in 0..4 {
            if active.0[q].mask_any() {
                let s = Lane4::splat_f32(f32::from(sampler));
                out[0].0[q] = x.0[q].add(s);
                out[1].0[q] = y.0[q].sub(z.0[q]);
                out[2].0[q] = z.0[q].mul(s);
                out[3].0[q] = x.0[q].add(y.0[q]).add(z.0[q]);
            }
        }
    }
}

fn run_fast_op_case(
    op: Op,
    initial: &[Lane16; FAST_REG_CAP],
    active: Lane16,
    sampler: &dyn crate::shader::ir::TextureSampler,
) -> ([Lane16; FAST_REG_CAP], u8) {
    let mut compiled = Vec::new();
    assert!(compile(&[op], &mut compiled), "{op:?}");
    let tag = compiled[0].tag();
    let ctx = Ctx {
        uniforms: &[],
        samplers: sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut actual = *initial;
    let mut vert = [Lane16::zero(); 4];
    let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs = Outs {
        vert: Some(&mut vert),
        frag: Some(&mut frag),
    };
    let mut masks = LaneMasks::new();
    run(
        &compiled,
        &[op],
        FastRegs(&mut actual),
        &mut masks,
        &ctx,
        &mut outs,
        active,
    );
    (actual, tag)
}

/// Direct `SampleCubeLod`/`TextureSize2D` writes and direct rare-math handlers match the wide
/// ops bit for bit across full, partial, one-per-quad and dead-quad masks, overlap and
/// out-of-range fallbacks.
#[test]
fn direct_texture_size_cube_lod_and_rare_math_match_wide_ops() {
    let mut initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
        Lane16::from_array(core::array::from_fn(|i| {
            ((r * 17 + i) as f32 - 100.0) * 0.37
        }))
    });
    initial[0] = Lane16::zero();
    let partial = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(7.0));
    let one_per_quad = Lane16([
        Lane4::mask_from_bools([true, false, false, false]),
        Lane4::mask_from_bools([false, true, false, false]),
        Lane4::mask_from_bools([false, false, true, false]),
        Lane4::mask_from_bools([false, false, false, true]),
    ]);
    let masks = [Lane16::all_ones(), partial, one_per_quad, parity_masks()[2]];
    let sampler = ProbeSampler;
    let ctx = Ctx {
        uniforms: &[],
        samplers: &sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let cases = [
        Op::SampleCubeLod {
            dst: 0,
            sampler: 1,
            dir: 10,
            lod: 14,
        },
        Op::SampleCubeLod {
            dst: 10,
            sampler: 1,
            dir: 10,
            lod: 14,
        },
        Op::SampleCubeLod {
            dst: 12,
            sampler: 1,
            dir: 10,
            lod: 14,
        },
        Op::SampleCubeLod {
            dst: 0,
            sampler: 1,
            dir: 10,
            lod: 1,
        },
        Op::SampleCubeLod {
            dst: 253,
            sampler: 1,
            dir: 10,
            lod: 14,
        },
        Op::SampleCubeLod {
            dst: 0,
            sampler: 1,
            dir: 254,
            lod: 14,
        },
        Op::SampleCubeLod {
            dst: 0,
            sampler: 1,
            dir: 253,
            lod: 14,
        },
        Op::TextureSize2D {
            dst: 0,
            sampler: 1,
            lod: 20,
        },
        Op::TextureSize2D {
            dst: 1,
            sampler: 2,
            lod: 20,
        },
        Op::TextureSize2D {
            dst: 254,
            sampler: 1,
            lod: 20,
        },
        Op::TextureSize2D {
            dst: 255,
            sampler: 1,
            lod: 20,
        },
        Op::TextureSize2D {
            dst: 0,
            sampler: 1,
            lod: 256,
        },
        Op::TextureSize2D {
            dst: 0,
            sampler: 1,
            lod: 255,
        },
    ];
    for op in cases {
        let want_tag = match op {
            Op::SampleCubeLod { dst, dir, lod, .. }
                if dst < FAST_REG_CAP as u16 - 3
                    && dir < FAST_REG_CAP as u16 - 2
                    && lod < FAST_REG_CAP as u16 =>
            {
                Tag::SampleCubeLod
            }
            Op::TextureSize2D { dst, lod, .. }
                if dst < FAST_REG_CAP as u16 - 1 && lod < FAST_REG_CAP as u16 =>
            {
                Tag::TextureSize2D
            }
            _ => Tag::Sample,
        };
        for active in masks {
            let mut expected = initial;
            exec_sample(&mut expected, &ctx, &active, op);
            let (actual, tag) = run_fast_op_case(op, &initial, active, &sampler);
            assert_eq!(tag, want_tag, "{op:?}");
            for (a, e) in actual.into_iter().zip(expected) {
                assert_eq!(
                    a.to_array().map(f32::to_bits),
                    e.to_array().map(f32::to_bits),
                    "{op:?}"
                );
            }
        }
    }

    for op in [
        Op::Mod { dst: 1, a: 2, b: 3 },
        Op::Mod { dst: 2, a: 2, b: 3 },
        Op::Mod { dst: 3, a: 2, b: 3 },
        Op::Mod {
            dst: 1,
            a: 300,
            b: 2,
        },
        Op::FloorMod { dst: 1, a: 2, b: 3 },
        Op::FloorMod { dst: 2, a: 2, b: 3 },
        Op::Trunc { dst: 1, src: 2 },
        Op::Trunc { dst: 2, src: 2 },
        Op::Trunc { dst: 1, src: 300 },
    ] {
        for active in masks {
            let mut expected = initial;
            exec_rare_math(&mut expected, op, 1.0);
            let (actual, _) = run_fast_op_case(op, &initial, active, &sampler);
            for (a, e) in actual.into_iter().zip(expected) {
                assert_eq!(
                    a.to_array().map(f32::to_bits),
                    e.to_array().map(f32::to_bits),
                    "{op:?}"
                );
            }
        }
    }
}

/// Programs with direct `SampleCubeLod`, `TextureSize2D`, `Trunc` and `FloorMod` compact and
/// fuse while keeping bit-identical fragment results.
#[test]
fn direct_texture_and_rare_math_ops_compact_and_match_wide_vm() {
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadConst { dst: 3, idx: 0 },
        Op::TextureSize2D {
            dst: 4,
            sampler: 0,
            lod: 3,
        },
        Op::SampleCubeLod {
            dst: 6,
            sampler: 0,
            dir: 0,
            lod: 3,
        },
        Op::Trunc { dst: 10, src: 0 },
        Op::FloorMod {
            dst: 11,
            a: 0,
            b: 3,
        },
        Op::StoreOutput { slot: 0, src: 4 },
        Op::StoreOutput { slot: 1, src: 5 },
        Op::StoreOutput { slot: 2, src: 6 },
        Op::StoreOutput { slot: 3, src: 7 },
        Op::StoreOutput { slot: 4, src: 10 },
        Op::StoreOutput { slot: 5, src: 11 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert!(tags.contains(&Tag::TextureSize2D), "{tags:?}");
    assert!(tags.contains(&Tag::SampleCubeLod), "{tags:?}");
    assert!(tags.contains(&Tag::Trunc), "{tags:?}");
    assert!(tags.contains(&Tag::FloorMod), "{tags:?}");
    assert_parity_masks(ops, 16, vec![(3, 2.0)], &parity_masks());
}

/// Direct `SampleCube` writes match the wide op bit for bit across full, partial, one-per-quad
/// and dead-quad masks, overlapping windows, non-contiguous and duplicated coordinates and
/// out-of-range register fallbacks.
#[test]
fn direct_sample_cube_matches_wide_op() {
    let mut initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
        Lane16::from_array(core::array::from_fn(|i| {
            ((r * 19 + i) as f32 - 120.0) * 0.41
        }))
    });
    initial[0] = Lane16::zero();
    let partial = Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(7.0));
    let one_per_quad = Lane16([
        Lane4::mask_from_bools([true, false, false, false]),
        Lane4::mask_from_bools([false, true, false, false]),
        Lane4::mask_from_bools([false, false, true, false]),
        Lane4::mask_from_bools([false, false, false, true]),
    ]);
    let masks = [Lane16::all_ones(), partial, one_per_quad, parity_masks()[2]];
    let sampler = ProbeSampler;
    let ctx = Ctx {
        uniforms: &[],
        samplers: &sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let cases = [
        Op::SampleCube {
            dst: 0,
            sampler: 1,
            x: 10,
            y: 11,
            z: 12,
        },
        Op::SampleCube {
            dst: 10,
            sampler: 1,
            x: 10,
            y: 11,
            z: 12,
        },
        Op::SampleCube {
            dst: 12,
            sampler: 2,
            x: 10,
            y: 11,
            z: 12,
        },
        Op::SampleCube {
            dst: 11,
            sampler: 1,
            x: 10,
            y: 11,
            z: 12,
        },
        Op::SampleCube {
            dst: 0,
            sampler: 3,
            x: 253,
            y: 254,
            z: 255,
        },
        Op::SampleCube {
            dst: 0,
            sampler: 1,
            x: 10,
            y: 13,
            z: 20,
        },
        Op::SampleCube {
            dst: 0,
            sampler: 1,
            x: 20,
            y: 20,
            z: 20,
        },
        Op::SampleCube {
            dst: 253,
            sampler: 1,
            x: 10,
            y: 11,
            z: 12,
        },
        Op::SampleCube {
            dst: 0,
            sampler: 1,
            x: 256,
            y: 1,
            z: 2,
        },
    ];
    for op in cases {
        let want_tag = match op {
            Op::SampleCube { dst, x, y, z, .. }
                if dst < FAST_REG_CAP as u16 - 3
                    && x < FAST_REG_CAP as u16
                    && y < FAST_REG_CAP as u16
                    && z < FAST_REG_CAP as u16 =>
            {
                Tag::SampleCube
            }
            _ => Tag::Sample,
        };
        for active in masks {
            let mut expected = initial;
            exec_sample(&mut expected, &ctx, &active, op);
            let (actual, tag) = run_fast_op_case(op, &initial, active, &sampler);
            assert_eq!(tag, want_tag, "{op:?}");
            for (a, e) in actual.into_iter().zip(expected) {
                assert_eq!(
                    a.to_array().map(f32::to_bits),
                    e.to_array().map(f32::to_bits),
                    "{op:?}"
                );
            }
        }
    }
}

/// Programs with `SampleCube` compact into `Tag::SampleCube` fast ops, drop the wide stream and
/// keep bit-identical fragment results.
#[test]
fn sample_cube_compacts_for_program() {
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::SampleCube {
            dst: 4,
            sampler: 1,
            x: 0,
            y: 1,
            z: 2,
        },
        Op::StoreOutput { slot: 0, src: 4 },
        Op::StoreOutput { slot: 1, src: 5 },
        Op::StoreOutput { slot: 2, src: 6 },
        Op::StoreOutput { slot: 3, src: 7 },
    ];
    let mut compacted = compiled(ops.clone(), 8, Vec::new());
    compacted.compact_for_program();
    let fast = compacted.fast_ops.as_deref().expect("SampleCube compacts");
    let tags: Vec<u8> = fast.iter().map(|op| op.tag()).collect();
    assert!(tags.contains(&Tag::SampleCube), "{tags:?}");
    assert!(!tags.contains(&Tag::Sample), "{tags:?}");
    assert!(compacted.ops.is_empty(), "the wide stream is dropped");
    assert_eq!(compacted.op_count(), ops.len());
    assert_parity_masks(ops, 8, Vec::new(), &parity_masks());
}

/// Out-of-range `SampleCube` registers stay on the `Tag::Sample` escape and keep the wide
/// stream instead of compacting.
#[test]
fn sample_cube_out_of_range_stays_on_sample_escape() {
    for op in [
        Op::SampleCube {
            dst: 253,
            sampler: 1,
            x: 0,
            y: 1,
            z: 2,
        },
        Op::SampleCube {
            dst: 0,
            sampler: 1,
            x: 256,
            y: 1,
            z: 2,
        },
    ] {
        let mut packed = Vec::new();
        assert!(compile(&[op], &mut packed), "{op:?}");
        assert_eq!(packed[0].tag(), Tag::Sample, "{op:?}");
        assert!(try_lower(&[op]).is_none(), "{op:?} must not lower");

        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            op,
            Op::StoreOutput { slot: 0, src: 0 },
        ];
        let mut compacted = compiled(ops.clone(), FAST_REG_CAP, Vec::new());
        compacted.compact_for_program();
        assert!(compacted.fast_ops.is_none(), "{op:?} keeps the wide stream");
        assert_eq!(compacted.ops.len(), ops.len());
    }
}

/// Runs `ops` through the packed stream and the wide interpreter from the same initial
/// registers and asserts every register matches bit for bit.
fn assert_program_parity(ops: &[Op], initial: &[Lane16; FAST_REG_CAP], active: Lane16) {
    let mut compiled = Vec::new();
    assert!(compile(ops, &mut compiled), "program lowers");
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut fast_regs = *initial;
    let mut wide_regs = *initial;
    let mut vert = [Lane16::zero(); 4];
    let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs_fast = Outs {
        vert: Some(&mut vert),
        frag: Some(&mut frag),
    };
    let mut vert_wide = [Lane16::zero(); 4];
    let mut frag_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs_wide = Outs {
        vert: Some(&mut vert_wide),
        frag: Some(&mut frag_wide),
    };
    let mut masks_fast = LaneMasks::new();
    let mut masks_wide = LaneMasks::new();
    run(
        &compiled,
        ops,
        FastRegs(&mut fast_regs),
        &mut masks_fast,
        &ctx,
        &mut outs_fast,
        active,
    );
    let regs = SliceRegs(&mut wide_regs[..]);
    run_impl(regs, &mut masks_wide, &ctx, &mut outs_wide, ops, active);
    for r in 0..FAST_REG_CAP {
        assert_eq!(
            fast_regs[r].to_array().map(f32::to_bits),
            wide_regs[r].to_array().map(f32::to_bits),
            "register {r} differs"
        );
    }
}

/// `Smoothstep` fast paths match the wide op for `e0 == e1`, NaN/inf edges, aliased
/// destinations and full, partial and dead-quad masks.
#[test]
fn smoothstep_fast_paths_match_wide_for_edges_and_masks() {
    let mut initial = [Lane16::zero(); FAST_REG_CAP];
    for (r, slot) in initial.iter_mut().enumerate() {
        *slot = Lane16::from_array(core::array::from_fn(|i| {
            ((r * 7 + i * 3) % 29) as f32 * 0.1 - 1.0
        }));
    }
    initial[1] = Lane16::from_array([
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.5,
        2.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1e-30,
        65_536.0,
        -65_536.0,
        0.25,
        0.75,
        3.0,
        -3.0,
    ]);
    initial[2] = Lane16::from_array(core::array::from_fn(|i| (i as f32) * 0.25 - 1.0));
    initial[3] = Lane16::from_array(core::array::from_fn(|i| 1.5 - (i as f32) * 0.125));
    let cases = [
        Op::Smoothstep {
            dst: 4,
            x: 1,
            e0: 2,
            e1: 3,
            count: 1,
            flags: 0b1111,
        },
        Op::Smoothstep {
            dst: 1,
            x: 1,
            e0: 2,
            e1: 3,
            count: 1,
            flags: 0b1111,
        },
        Op::Smoothstep {
            dst: 3,
            x: 1,
            e0: 2,
            e1: 3,
            count: 1,
            flags: 0b1111,
        },
        Op::Smoothstep {
            dst: 4,
            x: 1,
            e0: 2,
            e1: 2,
            count: 1,
            flags: 0b0111,
        },
        Op::Smoothstep {
            dst: 4,
            x: 1,
            e0: 2,
            e1: 3,
            count: 1,
            flags: 0b0111,
        },
        Op::Smoothstep {
            dst: 10,
            x: 1,
            e0: 4,
            e1: 6,
            count: 2,
            flags: 0,
        },
    ];
    for op in cases {
        let mut compiled = Vec::new();
        assert!(compile(&[op], &mut compiled), "{op:?}");
        assert_eq!(compiled[0].tag(), Tag::Smoothstep, "{op:?}");
        for active in parity_masks() {
            assert_program_parity(&[op], &initial, active);
        }
    }
}

/// Fused scalar op + sine chains match the wide stream for all three scalar shapes, aliased
/// operands, out-of-range and NaN sine inputs, and partial masks.
#[test]
fn scalar_sin_chain_edges_aliases_and_masks_match_wide() {
    let mut initial = [Lane16::zero(); FAST_REG_CAP];
    for (r, slot) in initial.iter_mut().enumerate() {
        *slot = Lane16::from_array(core::array::from_fn(|i| {
            ((r * 11 + i * 5) % 37) as f32 * 0.13 - 2.0
        }));
    }
    initial[1] = Lane16::from_array([
        0.0,
        -1.0,
        1.0,
        2.0,
        70_000.0,
        -70_000.0,
        f32::NAN,
        f32::INFINITY,
        -0.0,
        0.5,
        1e-6,
        -1e-6,
        65_536.0,
        -65_536.0,
        3.0,
        -3.0,
    ]);
    initial[2] = Lane16::from_array(core::array::from_fn(|i| (i as f32) * 0.25 - 1.5));
    initial[4] = Lane16::from_array([
        0.0,
        1.0,
        -1.0,
        50_000.0,
        -50_000.0,
        f32::NAN,
        f32::INFINITY,
        0.5,
        2.0,
        -2.0,
        3.0,
        -3.0,
        1e-6,
        -1e-6,
        65_536.0,
        -65_536.0,
    ]);
    initial[5] = Lane16::from_array(core::array::from_fn(|i| 1.5 - (i as f32) * 0.1));
    initial[8] = Lane16::from_array(core::array::from_fn(|i| ((i * 7) % 13) as f32 * 0.2 + 0.1));
    initial[10] = Lane16::from_array(core::array::from_fn(|i| ((i * 3) % 11) as f32 * 0.15 - 0.7));
    let tail = |write: u16| {
        [
            Op::MulAdd {
                dst: 3,
                a: 4,
                b: 5,
                c: write,
            },
            Op::Sin { dst: 7, src: 3 },
            Op::Mul { dst: 3, a: 7, b: 8 },
            Op::Fract { dst: 7, src: 3 },
        ]
    };
    let mut kind1 = vec![Op::Mul { dst: 9, a: 1, b: 2 }];
    kind1.extend(tail(9));
    let mut kind2 = vec![Op::Add { dst: 9, a: 1, b: 2 }];
    kind2.extend(tail(9));
    let mut cases = vec![
        kind1,
        kind2,
        vec![
            Op::Add { dst: 9, a: 1, b: 2 },
            Op::Mul {
                dst: 11,
                a: 9,
                b: 10,
            },
            Op::MulAdd {
                dst: 9,
                a: 4,
                b: 5,
                c: 11,
            },
            Op::Sin { dst: 7, src: 9 },
            Op::Mul { dst: 9, a: 7, b: 8 },
            Op::Fract { dst: 7, src: 9 },
        ],
    ];
    // `write_reg` as the multiply-add's `ob` operand, and `a2` aliasing a source register.
    cases.push(vec![
        Op::Add { dst: 9, a: 1, b: 2 },
        Op::MulAdd {
            dst: 3,
            a: 9,
            b: 5,
            c: 6,
        },
        Op::Sin { dst: 7, src: 3 },
        Op::Mul { dst: 3, a: 7, b: 8 },
        Op::Fract { dst: 7, src: 3 },
    ]);
    cases.push(vec![
        Op::Mul { dst: 9, a: 1, b: 2 },
        Op::MulAdd {
            dst: 1,
            a: 1,
            b: 5,
            c: 9,
        },
        Op::Sin { dst: 7, src: 1 },
        Op::Mul { dst: 1, a: 7, b: 8 },
        Op::Fract { dst: 7, src: 1 },
    ]);
    for ops in cases {
        let mut compiled = Vec::new();
        assert!(compile(&ops, &mut compiled), "{ops:?}");
        assert!(
            compiled.iter().any(|op| op.tag() == Tag::ScalarSinChain),
            "{ops:?}"
        );
        for active in parity_masks() {
            assert_program_parity(&ops, &initial, active);
        }
    }
}

/// Helpers extracted from `run` (`Dot3`, `Abs`, `Fract`, derivatives, `Mod`/`Trunc`) match
/// the wide stream across full, partial and dead-quad masks.
#[test]
fn extracted_fast_helpers_match_wide_ops() {
    let mut initial = [Lane16::zero(); FAST_REG_CAP];
    for (r, slot) in initial.iter_mut().enumerate() {
        *slot = Lane16::from_array(core::array::from_fn(|i| {
            let v = ((r * 13 + i * 7) % 31) as f32 * 0.27 - 4.0;
            if i == 6 {
                f32::NAN
            } else {
                v
            }
        }));
    }
    initial[2] = Lane16::from_array(core::array::from_fn(|i| {
        if i % 4 == 0 {
            0.0
        } else {
            (i as f32) * 0.5 - 3.0
        }
    }));
    let cases = [
        Op::Dot3 {
            dst: 10,
            a: 1,
            b: 4,
        },
        Op::Abs { dst: 10, src: 1 },
        Op::Fract { dst: 10, src: 1 },
        Op::DfDx { dst: 10, src: 1 },
        Op::DfDy { dst: 10, src: 1 },
        Op::Fwidth { dst: 10, src: 1 },
        Op::Mod {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::FloorMod {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Trunc { dst: 10, src: 1 },
    ];
    for op in cases {
        for active in parity_masks() {
            assert_program_parity(&[op], &initial, active);
        }
    }
}

const SIMPLE: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
void main() { if (v_xy.x < 0.5) discard; fragColor = vec4(v_xy, 0.25, 1.0); }"#;
const NESTED: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
void main() { if (v_xy.x > 0.25) { if (v_xy.x < 0.5) discard; }
  fragColor = vec4(v_xy, 0.5, 1.0); }"#;
const DOUBLE: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
void main() { if (v_xy.x < 0.3) discard; if (v_xy.y > 0.7) discard;
  fragColor = vec4(v_xy, 0.75, 1.0); }"#;
const DERIV: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
void main() { if (v_xy.x < 0.5) discard;
  float value = v_xy.x * 3.0 + v_xy.y;
  fragColor = vec4(dFdx(value), dFdy(value), value, 1.0); }"#;
const DEPTH: &str = r#"#version 300 es
precision highp float; in vec2 v_xy;
layout(location = 0) out vec4 c0; layout(location = 1) out vec4 c1;
void main() { if (v_xy.x < 0.5) discard; gl_FragDepth = v_xy.y * 0.5 + 0.25;
  c0 = vec4(v_xy, 0.25, 1.0); c1 = vec4(v_xy.yx, 0.75, 1.0); }"#;
const LOOP: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
void main() { float acc = 0.0; int n = int(v_xy.y * 3.0) + 1;
  for (int i = 0; i < n; i++) { if (v_xy.x < 0.5) discard; acc += v_xy.y; }
  fragColor = vec4(acc, v_xy.x, 0.0, 1.0); }"#;
const EARLY: &str = r#"#version 300 es
precision highp float; in vec2 v_xy; out vec4 fragColor;
float pick(vec2 v) { if (v.y > 0.5) return 1.0; if (v.x < 0.5) discard; return v.x; }
void main() { fragColor = vec4(pick(v_xy), v_xy.y, 0.0, 1.0); }"#;
const MX: [f32; 16] = [
    0.1, 0.7, 0.2, 0.8, 0.3, 0.9, 0.45, 0.55, 0.05, 0.95, 0.25, 0.75, 0.35, 0.65, 0.15, 0.85,
];
const MY: [f32; 16] = [
    0.5, 0.1, 0.9, 0.2, 0.8, 0.3, 0.7, 0.4, 0.6, 0.05, 0.95, 0.15, 0.85, 0.25, 0.75, 0.35,
];
type Xs = [f32; 16];
type Pred = fn(f32, f32) -> bool;
type Case = (Name, Src, Xs, Xs, bool, Pred);
type Name = &'static str;
type Src = &'static str;
fn mask16(bits: u16) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::mask_from_bools(core::array::from_fn(|i| bits & (1 << (q * 4 + i)) != 0))
    }))
}
fn assert_outputs_match_on(name: &str, mask: Lane16, a: &[[Lane16; 4]], b: &[[Lane16; 4]]) {
    let bits = mask.to_u32_array();
    for row in 0..MAX_OUTS {
        for channel in 0..4 {
            for lane in 0..16 {
                if bits[lane] != 0 {
                    let ab = a[row][channel].to_array().map(f32::to_bits);
                    let bb = b[row][channel].to_array().map(f32::to_bits);
                    assert_eq!(ab[lane], bb[lane], "{name}: {row}.{channel} lane {lane}");
                }
            }
        }
    }
}
/// Compiles a fragment shader and runs it on the packed stream and the wide interpreter,
/// asserting equal alive masks and bit-identical outputs on the alive lanes.
fn run_glsl_discard_parity(
    name: &str,
    src: &str,
    inputs: &[Lane16],
    active: Lane16,
    expect_fused: bool,
) -> (Lane16, [[Lane16; 4]; MAX_OUTS]) {
    let raw = compile_stage(src, ShaderStage::Fragment, GlApi::WebGl2)
        .unwrap_or_else(|e| panic!("{name}: compile failed: {e}"));
    let shader = optimize_and_verify(raw).unwrap_or_else(|e| panic!("{name}: {e}"));
    let fast_ops = try_lower(&shader.ops).unwrap_or_else(|| panic!("{name}: no packed stream"));
    let tags: Vec<u8> = fast_ops.iter().map(|op| op.tag()).collect();
    let fused = tags.contains(&Tag::MaskDiscard);
    let has_discard = tags.contains(&Tag::Discard);
    assert_eq!(fused, expect_fused, "{name}: fused={fused}, tags={tags:?}");
    assert!(expect_fused || has_discard, "{name}: {tags:?}");
    let mut fast_shader = shader.clone();
    fast_shader.fast_ops = Some(fast_ops);
    fast_shader.ops = Vec::new();
    let mut wide_shader = shader;
    wide_shader.num_regs = FAST_REG_CAP + 1;
    let z = Lane16::zero();
    let builtins = FragmentBuiltins {
        frag_coord_x: z,
        frag_coord_y: z,
        frag_coord_z: z,
        frag_coord_w: z,
        front_facing: z,
        point_coord_x: z,
        point_coord_y: z,
    };
    let run = |vm: &mut ShaderVm, shader: &CompiledShader, out: &mut [[Lane16; 4]; MAX_OUTS]| {
        vm.init_draw(shader, &[], &NullSampler);
        vm.exec_fragment(shader, &[], &NullSampler, &builtins, inputs, active, out)
    };
    let mut fo = [[Lane16::zero(); 4]; MAX_OUTS];
    let mut wo = [[Lane16::zero(); 4]; MAX_OUTS];
    let mut fast_vm = ShaderVm::new();
    let mut wide_vm = ShaderVm::new();
    let fa = run(&mut fast_vm, &fast_shader, &mut fo);
    let wa = run(&mut wide_vm, &wide_shader, &mut wo);
    assert_eq!(fa.to_u32_array(), wa.to_u32_array(), "{name}: alive");
    assert_outputs_match_on(name, fa, &fo, &wo);
    (fa, fo)
}
/// Runs one discard case and asserts the alive mask is the active lanes minus those
/// its `discarded` predicate selects.
fn check_discard_case(case: Case, active: Lane16) -> (Lane16, [[Lane16; 4]; MAX_OUTS]) {
    let (name, src, x, y, expect_fused, discarded) = case;
    let inputs = [Lane16::from_array(x), Lane16::from_array(y)];
    let run = run_glsl_discard_parity(name, src, &inputs, active, expect_fused);
    let active_bits = active.to_u32_array();
    let bits = (0..16).fold(0u16, |bits, lane| {
        let hit = active_bits[lane] != 0 && discarded(x[lane], y[lane]);
        bits | (u16::from(hit) << lane)
    });
    let got = run.0.to_u32_array();
    let want = mask16(!bits).to_u32_array();
    assert_eq!(got, want, "{name}: alive mask");
    run
}
fn simple_discard(active: Lane16) -> (Lane16, [[Lane16; 4]; MAX_OUTS]) {
    let case: Case = ("simple", SIMPLE, MX, MY, true, |x, _| x < 0.5);
    check_discard_case(case, active)
}
/// Every shape outside a loop fuses into `MaskDiscard` and matches the wide interpreter, also
/// when a lane that returned early meets the discard condition; a discard in a loop stays unfused.
#[test]
fn discard_cases_match_the_wide_interpreter() {
    let quad_x: [f32; 16] = core::array::from_fn(|i| if i % 4 == 0 { 0.2 } else { 0.7 });
    let cases: [Case; 9] = [
        ("mixed", SIMPLE, MX, MY, true, |x, _| x < 0.5),
        ("all-off", SIMPLE, [0.05; 16], MY, true, |x, _| x < 0.5),
        ("all-on", SIMPLE, [0.95; 16], MY, true, |x, _| x < 0.5),
        ("nested", NESTED, MX, MY, true, |x, _| x > 0.25 && x < 0.5),
        ("double", DOUBLE, MX, MY, true, |x, y| x < 0.3 || y > 0.7),
        ("deriv", DERIV, quad_x, MY, true, |x, _| x < 0.5),
        ("depth-mrt", DEPTH, MX, MY, true, |x, _| x < 0.5),
        ("loop-neg", LOOP, MX, MY, false, |x, _| x < 0.5),
        ("early", EARLY, MX, MY, true, |x, y| y <= 0.5 && x < 0.5),
    ];
    for case in cases {
        check_discard_case(case, Lane16::all_ones());
    }
}
/// A partial incoming active mask must not change the alive mask or outputs of its active
/// lanes, and the inactive lanes must not be discarded.
#[test]
fn fused_discard_respects_a_partial_active_mask() {
    let full = simple_discard(Lane16::all_ones());
    let active = mask16(0xFDFB);
    let partial = simple_discard(active);
    let active_bits = active.to_u32_array();
    let full_alive = full.0.to_u32_array();
    let partial_alive = partial.0.to_u32_array();
    for lane in 0..16 {
        if active_bits[lane] != 0 {
            assert_eq!(partial_alive[lane], full_alive[lane], "partial lane {lane}");
        }
    }
    assert_outputs_match_on("partial", active, &partial.1, &full.1);
}
