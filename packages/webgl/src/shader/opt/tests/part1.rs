// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer unit tests, first group: pipeline, CSE, fusion, and if-conversion.

use super::*;

pub(super) fn frag(
    ops: Vec<Op>,
    num_regs: u16,
    consts: Vec<(u16, f32)>,
    uniforms: Vec<(u16, u16)>,
) -> RawShader {
    RawShader {
        stage: ShaderStage::Fragment,
        ops,
        num_regs,
        const_inits: consts,
        uniform_inits: uniforms,
        one_reg: 0,
        reflection: ShaderReflection::default(),
    }
}

pub(super) fn lanes(f: impl Fn(usize) -> f32) -> Lane16 {
    Lane16::from_array(core::array::from_fn(f))
}

pub(super) fn frag_builtins() -> FragmentBuiltins {
    FragmentBuiltins {
        frag_coord_x: lanes(|i| i as f32 + 0.5),
        frag_coord_y: lanes(|i| (i as f32) * 2.0 + 0.25),
        frag_coord_z: lanes(|_| 0.5),
        frag_coord_w: lanes(|i| 1.0 / (i as f32 + 2.0)),
        front_facing: Lane16::all_ones(),
        point_coord_x: lanes(|i| i as f32 * 0.125),
        point_coord_y: lanes(|i| i as f32 * 0.25),
    }
}

pub(super) fn varyings() -> Vec<Lane16> {
    (0..4)
        .map(|s| lanes(|i| i as f32 * 0.5 + s as f32))
        .collect()
}

pub(super) fn bits(lane: Lane16) -> [u32; 16] {
    let mut out = [0u32; 16];
    for q in 0..4usize {
        out[q * 4..q * 4 + 4].copy_from_slice(&lane.0[q].to_bits());
    }
    out
}

pub(super) fn run_fragment(
    shader: &CompiledShader,
    uniforms: &[f32],
    inputs: &[Lane16],
    active: Lane16,
) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
    let mut vm = ShaderVm::new();
    vm.init_draw(shader, uniforms, &NullSampler);
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let alive = vm.exec_fragment(
        shader,
        uniforms,
        &NullSampler,
        &frag_builtins(),
        inputs,
        active,
        &mut outputs,
    );
    (outputs, alive)
}

/// Runs the raw and optimized shaders through the VM and compares every output lane.
pub(super) fn differential(
    raw: RawShader,
    uniforms: &[f32],
    inputs: &[Lane16],
    active: Lane16,
    tolerance: Option<f32>,
) -> CompiledShader {
    let mut plain = raw.clone().unoptimized();
    // `unoptimized()` skips the optimizer that fills `builtin_mask`, which the VM trusts.
    plain.reflection.builtin_mask = loaded_builtin_mask(&plain.ops);
    let optimized = optimize_and_verify(raw).expect("optimizer accepts the shader");
    let (out_plain, alive_plain) = run_fragment(&plain, uniforms, inputs, active);
    let (out_opt, alive_opt) = run_fragment(&optimized, uniforms, inputs, active);
    assert_eq!(bits(alive_plain), bits(alive_opt), "surviving lanes differ");
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            match tolerance {
                None => assert_eq!(
                    bits(out_plain[slot][c]),
                    bits(out_opt[slot][c]),
                    "slot {slot} channel {c} differs"
                ),
                Some(tol) => {
                    let (a, b) = (out_plain[slot][c].to_array(), out_opt[slot][c].to_array());
                    for i in 0..16 {
                        assert!(
                            (a[i] - b[i]).abs() <= tol,
                            "slot {slot} channel {c} lane {i}: {} vs {}",
                            a[i],
                            b[i]
                        );
                    }
                }
            }
        }
    }
    optimized
}

pub(super) fn stores(base: u16) -> Vec<Op> {
    (0..4u16)
        .map(|c| Op::StoreOutput {
            slot: c,
            src: base + c,
        })
        .collect()
}

/// Loads `frag_coord_x` into r0 and varying slots 0..4 into r1..r4.
pub(super) fn prologue() -> Vec<Op> {
    let mut ops = vec![Op::LoadBuiltin {
        dst: 0,
        id: builtin_id::FRAG_COORD_X,
    }];
    ops.extend((0..4u16).map(|s| Op::LoadInput {
        dst: s + 1,
        slot: s,
    }));
    ops
}

pub(super) fn with_prologue(mut body: Vec<Op>) -> Vec<Op> {
    let mut ops = prologue();
    ops.append(&mut body);
    ops
}

/// Runs `if_convert` with a register budget just past every register the input uses.
pub(super) fn convert(ops: &[Op]) -> Vec<Op> {
    let mut next = super::max_reg(ops);
    super::if_convert(ops, &mut next, &[], true, &mut super::RegRefs::default())
        .map(|converted| *converted)
        .unwrap_or_else(|| ops.to_vec())
}

#[test]
pub(super) fn branches_match_the_unoptimized_shader() {
    // if (fx < 8.0) { out0 = 1; out1 = 2; } else { out2 = 2; }
    let mut body = vec![
        Op::Mov { dst: 20, src: 7 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
        Op::Lt {
            dst: 10,
            a: 0,
            b: 8,
        },
        Op::MaskPush { cond: 10, skip: 13 },
        Op::MaskedMov { dst: 20, src: 5 },
        Op::MaskedMov { dst: 21, src: 6 },
        Op::MaskElse { skip: 15 },
        Op::MaskedMov { dst: 22, src: 6 },
        Op::MaskPop,
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 2.0), (7, 0.0), (8, 8.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.num_regs < 24,
        "allocation should shrink the register file, got {}",
        optimized.num_regs
    );
}

#[test]
pub(super) fn loops_with_break_match_the_unoptimized_shader() {
    // acc = 0; for (i = 0; i < 4; i++) { if (i == 2) break; acc += i; }
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 11, src: 7 },
        Op::LoopLt {
            a: 10,
            b: 6,
            exit: 15,
        },
        Op::Eq {
            dst: 12,
            a: 10,
            b: 8,
        },
        Op::MaskPush { cond: 12, skip: 11 },
        Op::Jump { target: 15 },
        Op::MaskPop,
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 10,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 7 },
        Op::Mov { dst: 20, src: 11 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 5 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 4.0), (7, 0.0), (8, 2.0)],
        Vec::new(),
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn fuses_mul_add_and_sin_cos() {
    let mut body = vec![
        Op::Mul {
            dst: 10,
            a: 1,
            b: 6,
        },
        Op::Add {
            dst: 11,
            a: 10,
            b: 7,
        },
        Op::Sin { dst: 12, src: 2 },
        Op::Cos { dst: 13, src: 2 },
        Op::Mov { dst: 14, src: 7 },
    ];
    body.extend(stores(11));
    let raw = frag(
        with_prologue(body),
        15,
        vec![(6, 3.0), (7, 0.5)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MulAdd { .. })),
        "expected a fused MulAdd: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::SinCos { .. })),
        "expected a fused SinCos: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn hoists_uniform_only_ops_into_setup() {
    // t = u0 * u1 + 0.5; out = t + varying.x
    let mut body = vec![
        Op::Mul { dst: 8, a: 5, b: 6 },
        Op::Add { dst: 9, a: 8, b: 7 },
        Op::Add {
            dst: 10,
            a: 9,
            b: 1,
        },
        Op::Mov { dst: 11, src: 7 },
        Op::Mov { dst: 12, src: 7 },
        Op::Mov { dst: 13, src: 7 },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        14,
        vec![(7, 0.5)],
        vec![(5, 0), (6, 1)],
    );
    let optimized = differential(raw, &[2.0, 3.0], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .setup_ops
            .iter()
            .any(|op| matches!(op, Op::MulAdd { .. } | Op::Mul { .. } | Op::Add { .. })),
        "uniform arithmetic should be hoisted: {:?}",
        optimized.setup_ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .all(|op| !matches!(op, Op::MulAdd { .. } | Op::Mul { .. })),
        "the uniform-only multiply should leave the per-fragment ops: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn rewrites_division_by_a_uniform_as_a_reciprocal_multiply() {
    let mut body = vec![
        Op::Div {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::Mov { dst: 11, src: 7 },
        Op::Mov { dst: 12, src: 7 },
        Op::Mov { dst: 13, src: 7 },
    ];
    body.extend(stores(10));
    let raw = frag(with_prologue(body), 14, vec![(7, 0.0)], vec![(5, 0)]);
    let optimized = differential(raw, &[4.0], &varyings(), Lane16::all_ones(), Some(1e-6));
    assert!(
        optimized
            .setup_ops
            .iter()
            .any(|op| matches!(op, Op::Div { .. })),
        "the reciprocal should be computed in setup_ops: {:?}",
        optimized.setup_ops
    );
    assert!(
        optimized.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
        "the per-fragment division should be gone: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn coalesces_vector_runs() {
    let mut body = vec![
        Op::Add {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::Add {
            dst: 11,
            a: 2,
            b: 6,
        },
        Op::Add {
            dst: 12,
            a: 3,
            b: 7,
        },
        Op::Add {
            dst: 13,
            a: 4,
            b: 8,
        },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        14,
        vec![(5, 1.0), (6, 2.0), (7, 3.0), (8, 4.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecBin { count: 4, .. })),
        "expected a vec4 add: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn drop_identity_moves_removes_vec_mov_aliases() {
    let ops = vec![
        Op::Mov { dst: 3, src: 3 },
        Op::VecMov {
            count: 3,
            dst: 4,
            src: 4,
        },
        Op::VecMov {
            count: 2,
            dst: 5,
            src: 6,
        },
        Op::Mov { dst: 7, src: 8 },
    ];
    let out = super::drop_identity_moves(ops);
    assert_eq!(
        out,
        vec![
            Op::VecMov {
                count: 2,
                dst: 5,
                src: 6
            },
            Op::Mov { dst: 7, src: 8 }
        ]
    );
}

pub(super) fn compiled_shader(
    ops: Vec<Op>,
    num_regs: usize,
    consts: Vec<(u16, f32)>,
) -> CompiledShader {
    let reflection = ShaderReflection {
        builtin_mask: loaded_builtin_mask(&ops),
        ..Default::default()
    };
    CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs,
        const_inits: consts,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection,
    }
}

/// Runs `fuse_vec_fmsub` over a bare op list, returning the rewritten body.
pub(super) fn fmsub_ops(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> Vec<Op> {
    let mut shader = compiled_shader(ops, num_regs, consts);
    super::fuse_vec_fmsub(&mut shader);
    shader.ops
}

pub(super) fn copy_group_ops(source_read_after: bool) -> Vec<Op> {
    let mut ops = vec![
        Op::LoadBuiltin {
            dst: 0,
            id: builtin_id::FRAG_COORD_X,
        },
        Op::LoadInput { dst: 1, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::LoadInput { dst: 3, slot: 2 },
        Op::VecMov {
            count: 3,
            dst: 10,
            src: 1,
        },
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 1, src: 11 },
        Op::StoreOutput { slot: 2, src: 12 },
    ];
    let tail = if source_read_after { 1 } else { 0 };
    ops.push(Op::Mov { dst: 20, src: tail });
    ops.push(Op::StoreOutput { slot: 3, src: 20 });
    ops
}

#[test]
pub(super) fn coalesces_vec_mov_group_onto_its_dead_source() {
    let mut shader = compiled_shader(copy_group_ops(false), 24, Vec::new());
    let plain = shader.clone();
    super::allocate_registers(&mut shader);
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "the coalesced VecMov should become an identity: {:?}",
        shader.ops
    );
    assert!(
        shader.num_regs < plain.num_regs,
        "allocation should shrink the file"
    );
    let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
    let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
    assert_eq!(bits(alive_a), bits(alive_b));
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            assert_eq!(
                bits(a[slot][c]),
                bits(b[slot][c]),
                "slot {slot} channel {c}"
            );
        }
    }
}

#[test]
pub(super) fn keeps_vec_mov_when_the_source_is_live_after_it() {
    let mut shader = compiled_shader(copy_group_ops(true), 24, Vec::new());
    let plain = shader.clone();
    super::allocate_registers(&mut shader);
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "a live source must block coalescing: {:?}",
        shader.ops
    );
    let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
    let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
    assert_eq!(bits(alive_a), bits(alive_b));
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            assert_eq!(
                bits(a[slot][c]),
                bits(b[slot][c]),
                "slot {slot} channel {c}"
            );
        }
    }
}

pub(super) fn fold_ops(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> Vec<Op> {
    let mut shader = compiled_shader(ops, 24, consts);
    super::fold_constants(&mut shader, &mut super::Scratch::default());
    shader.ops
}

#[test]
pub(super) fn folds_double_negation_abs_and_min_max_identities() {
    let out = fold_ops(
        vec![
            Op::Neg { dst: 10, src: 1 },
            Op::Neg { dst: 11, src: 10 },
            Op::Abs { dst: 12, src: 2 },
            Op::Abs { dst: 13, src: 12 },
            Op::Min {
                dst: 14,
                a: 3,
                b: 3,
            },
            Op::Max {
                dst: 15,
                a: 4,
                b: 4,
            },
        ],
        Vec::new(),
    );
    assert_eq!(out[1], Op::Mov { dst: 11, src: 1 });
    assert_eq!(out[3], Op::Mov { dst: 13, src: 12 });
    assert_eq!(out[4], Op::Mov { dst: 14, src: 3 });
    assert_eq!(out[5], Op::Mov { dst: 15, src: 4 });
}

#[test]
pub(super) fn does_not_fold_double_negation_after_the_inner_source_is_rewritten() {
    let out = fold_ops(
        vec![
            Op::Neg { dst: 10, src: 1 },
            Op::Mov { dst: 1, src: 2 },
            Op::Neg { dst: 11, src: 10 },
        ],
        Vec::new(),
    );
    assert!(matches!(out[2], Op::Neg { dst: 11, src: 10 }), "{out:?}");
}

#[test]
pub(super) fn folds_one_over_sqrt_into_rsqrt() {
    let out = fold_ops(
        vec![
            Op::Sqrt { dst: 10, src: 1 },
            Op::Div {
                dst: 11,
                a: 5,
                b: 10,
            },
        ],
        vec![(5, 1.0)],
    );
    assert_eq!(out[1], Op::Rsqrt { dst: 11, src: 1 });
}

#[test]
pub(super) fn does_not_fold_one_over_sqrt_after_the_operand_is_rewritten() {
    let out = fold_ops(
        vec![
            Op::Sqrt { dst: 10, src: 1 },
            Op::Mov { dst: 1, src: 2 },
            Op::Div {
                dst: 11,
                a: 5,
                b: 10,
            },
        ],
        vec![(5, 1.0)],
    );
    assert!(matches!(out[2], Op::Div { .. }), "{out:?}");
}

#[test]
pub(super) fn fuses_non_adjacent_sin_and_cos_in_one_block() {
    let out = super::fuse_sincos(vec![
        Op::Sin { dst: 10, src: 1 },
        Op::Add {
            dst: 20,
            a: 2,
            b: 3,
        },
        Op::Cos { dst: 11, src: 1 },
        Op::Mov { dst: 30, src: 10 },
    ]);
    assert_eq!(
        out[0],
        Op::SinCos {
            dst_sin: 10,
            dst_cos: 11,
            src: 1
        }
    );
    assert_eq!(out.len(), 3);
    assert!(!out.iter().any(|op| matches!(op, Op::Cos { .. })));
}

#[test]
pub(super) fn keeps_sin_and_cos_apart_when_the_source_changes_between() {
    let out = super::fuse_sincos(vec![
        Op::Sin { dst: 10, src: 1 },
        Op::Mov { dst: 1, src: 2 },
        Op::Cos { dst: 11, src: 1 },
    ]);
    assert!(
        !out.iter().any(|op| matches!(op, Op::SinCos { .. })),
        "{out:?}"
    );
    assert!(out.iter().any(|op| matches!(op, Op::Cos { .. })));
}

#[test]
pub(super) fn cse_reuses_cross3_and_norm3_results() {
    let mut ops = vec![
        Op::Cross3 {
            dst: 10,
            a: 1,
            b: 4,
        },
        Op::Cross3 {
            dst: 20,
            a: 1,
            b: 4,
        },
        Op::Norm3 { dst: 30, src: 1 },
        Op::Norm3 { dst: 40, src: 1 },
    ];
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    assert_eq!(
        ops[1],
        Op::VecMov {
            count: 3,
            dst: 20,
            src: 10
        }
    );
    assert_eq!(
        ops[3],
        Op::VecMov {
            count: 3,
            dst: 40,
            src: 30
        }
    );
}

#[test]
pub(super) fn cse_does_not_reuse_cross3_after_an_input_is_rewritten() {
    let mut ops = vec![
        Op::Cross3 {
            dst: 10,
            a: 1,
            b: 4,
        },
        Op::Mov { dst: 1, src: 2 },
        Op::Cross3 {
            dst: 20,
            a: 1,
            b: 4,
        },
    ];
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    assert!(matches!(ops[2], Op::Cross3 { .. }), "{ops:?}");
}

#[test]
pub(super) fn eliminates_dead_texture_samples_only_when_every_channel_is_dead() {
    let dead = vec![
        Op::Sample2D {
            dst: 2,
            sampler: 0,
            u: 0,
            v: 1,
        },
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let out = super::eliminate_dead_ops(dead, 8, &mut super::RegRefs::default());
    assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 0 }]);

    // Negative control: reading any one channel, including `.a` at `dst + 3`, keeps the
    // sample and its inputs.
    for src in 2..6u16 {
        let kept = vec![
            Op::Sample2D {
                dst: 2,
                sampler: 0,
                u: 0,
                v: 1,
            },
            Op::StoreOutput { slot: 0, src },
        ];
        let out = super::eliminate_dead_ops(kept.clone(), 8, &mut super::RegRefs::default());
        assert_eq!(out, kept, "channel {src} is live");
    }

    let dead_size = vec![
        Op::TextureSize2D {
            dst: 2,
            sampler: 0,
            lod: 0,
        },
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let out = super::eliminate_dead_ops(dead_size, 8, &mut super::RegRefs::default());
    assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 0 }]);

    let kept_size = vec![
        Op::TextureSize2D {
            dst: 2,
            sampler: 0,
            lod: 0,
        },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let out = super::eliminate_dead_ops(kept_size.clone(), 8, &mut super::RegRefs::default());
    assert_eq!(out, kept_size, "the height channel is live");
}

#[test]
pub(super) fn cse_merges_identical_texture_size_queries() {
    let mut ops = vec![
        Op::TextureSize2D {
            dst: 10,
            sampler: 0,
            lod: 4,
        },
        Op::TextureSize2D {
            dst: 12,
            sampler: 0,
            lod: 4,
        },
        Op::TextureSize2D {
            dst: 14,
            sampler: 0,
            lod: 4,
        },
        Op::TextureSize2D {
            dst: 16,
            sampler: 0,
            lod: 4,
        },
    ];
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, Op::TextureSize2D { .. }))
            .count(),
        1,
        "{ops:?}"
    );
    for (i, dst) in [(1, 12), (2, 14), (3, 16)] {
        assert_eq!(
            ops[i],
            Op::VecMov {
                count: 2,
                dst,
                src: 10
            },
            "{ops:?}"
        );
    }

    let mut vec3 = vec![
        Op::TextureSize3D {
            dst: 10,
            sampler: 2,
            lod: 4,
        },
        Op::TextureSize3D {
            dst: 13,
            sampler: 2,
            lod: 4,
        },
    ];
    let regs = super::max_reg(&vec3);
    super::eliminate_common_subexprs(&mut vec3, regs, &mut super::Scratch::default());
    assert_eq!(
        vec3[1],
        Op::VecMov {
            count: 3,
            dst: 13,
            src: 10
        }
    );
}

#[test]
pub(super) fn cse_keeps_texture_size_queries_apart_by_sampler_lod_and_block() {
    let mut ops = vec![
        Op::TextureSize2D {
            dst: 10,
            sampler: 0,
            lod: 4,
        },
        Op::TextureSize2D {
            dst: 12,
            sampler: 0,
            lod: 5,
        },
        Op::TextureSize2D {
            dst: 14,
            sampler: 1,
            lod: 4,
        },
        Op::TextureSize2D {
            dst: 16,
            sampler: 0,
            lod: 4,
        },
    ];
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    assert!(matches!(ops[1], Op::TextureSize2D { .. }), "{ops:?}");
    assert!(matches!(ops[2], Op::TextureSize2D { .. }), "{ops:?}");
    assert_eq!(
        ops[3],
        Op::VecMov {
            count: 2,
            dst: 16,
            src: 10
        }
    );

    // A write to the `lod` register invalidates the available query.
    let mut rewritten = vec![
        Op::TextureSize2D {
            dst: 10,
            sampler: 0,
            lod: 4,
        },
        Op::Mov { dst: 4, src: 5 },
        Op::TextureSize2D {
            dst: 12,
            sampler: 0,
            lod: 4,
        },
    ];
    let regs = super::max_reg(&rewritten);
    super::eliminate_common_subexprs(&mut rewritten, regs, &mut super::Scratch::default());
    assert!(
        matches!(rewritten[2], Op::TextureSize2D { .. }),
        "{rewritten:?}"
    );

    // A block boundary separates otherwise identical queries.
    let mut split = vec![
        Op::TextureSize2D {
            dst: 10,
            sampler: 0,
            lod: 4,
        },
        Op::Jump { target: 2 },
        Op::TextureSize2D {
            dst: 12,
            sampler: 0,
            lod: 4,
        },
    ];
    let regs = super::max_reg(&split);
    super::eliminate_common_subexprs(&mut split, regs, &mut super::Scratch::default());
    assert!(matches!(split[2], Op::TextureSize2D { .. }), "{split:?}");
}

#[test]
pub(super) fn complex_shader_stays_within_the_fast_register_cap() {
    let vs = r#"
            attribute vec3 a_pos;
            uniform mat4 u_mvp;
            varying vec3 v_world;
            varying vec3 v_normal;
            void main() {
                v_world = a_pos;
                v_normal = a_pos;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }
        "#;
    let fs = r#"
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
    let program = crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl1, &[])
        .expect("the lit-torus shader compiles");
    assert!(
        program.fs.num_regs <= super::FAST_REG_LIMIT,
        "fragment stage uses {} registers, past the fast path",
        program.fs.num_regs
    );
    assert!(
        program.vs.num_regs <= super::FAST_REG_LIMIT,
        "vertex stage uses {} registers, past the fast path",
        program.vs.num_regs
    );
}

#[test]
pub(super) fn loop_invariant_vec_mov_coalesces_onto_its_source() {
    let ops = vec![
        Op::VecLoadInput {
            dst: 1,
            slot: 0,
            count: 3,
        },
        Op::Mov { dst: 0, src: 5 },
        Op::LoopLt {
            a: 0,
            b: 6,
            exit: 7,
        },
        Op::VecMov {
            count: 3,
            dst: 10,
            src: 1,
        },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 3,
            dst: 13,
            a: 10,
            b: 1,
        },
        Op::Add { dst: 0, a: 0, b: 7 },
        Op::LoopEnd { target: 2 },
        Op::StoreOutput { slot: 0, src: 13 },
        Op::StoreOutput { slot: 1, src: 14 },
        Op::StoreOutput { slot: 2, src: 15 },
    ];
    let mut shader = compiled_shader(ops, 20, vec![(5, 0.0), (6, 3.0), (7, 1.0)]);
    let plain = shader.clone();
    super::allocate_registers(&mut shader);
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "the loop-invariant copy should coalesce away: {:?}",
        shader.ops
    );
    let (a, alive_a) = run_fragment(&plain, &[], &varyings(), Lane16::all_ones());
    let (b, alive_b) = run_fragment(&shader, &[], &varyings(), Lane16::all_ones());
    assert_eq!(bits(alive_a), bits(alive_b));
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            assert_eq!(
                bits(a[slot][c]),
                bits(b[slot][c]),
                "slot {slot} channel {c}"
            );
        }
    }
}

#[test]
pub(super) fn local_indexed_arrays_match_the_unoptimized_shader() {
    // array[clamp(idx)] = v; out = array[clamp(idx)]
    let mut body = vec![
        Op::StoreRegIndexed {
            base: 10,
            idx: 1,
            stride: 1,
            len: 2,
            src: 2,
        },
        Op::LoadRegIndexed {
            dst: 20,
            base: 10,
            idx: 1,
            stride: 1,
            len: 2,
        },
        Op::Mov { dst: 21, src: 12 },
        Op::Mov { dst: 22, src: 12 },
        Op::Mov { dst: 23, src: 12 },
    ];
    body.extend(stores(20));
    let raw = frag(with_prologue(body), 24, vec![(12, 0.0)], Vec::new());
    let inputs = vec![lanes(|i| (i % 2) as f32), lanes(|i| i as f32 * 0.25)];
    differential(raw, &[], &inputs, Lane16::all_ones(), None);
}

#[test]
pub(super) fn discard_retires_only_the_masked_lanes() {
    // if (fx < 8.5) discard; out = color;
    let mut body = vec![
        Op::Lt {
            dst: 10,
            a: 0,
            b: 8,
        },
        Op::MaskPush { cond: 10, skip: 8 },
        Op::Discard,
        Op::MaskPop,
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(8, 8.5), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
        Vec::new(),
    );
    let partial = Lane16([
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::mask_from_bools([false, false, true, true]),
        Lane4::all_ones(),
        Lane4::mask_from_bools([true, true, false, false]),
    ]);
    differential(raw, &[], &varyings(), partial, None);
}

#[test]
pub(super) fn rejects_out_of_bounds_registers() {
    let shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::Mov { dst: 5, src: 0 }],
        num_regs: 2,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(verify(&shader).is_err(), "register 5 is past num_regs");
}

#[test]
pub(super) fn rejects_out_of_bounds_register_ranges() {
    let sample = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::Sample2D {
            dst: 2,
            sampler: 0,
            u: 0,
            v: 1,
        }],
        num_regs: 4,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(verify(&sample).is_err(), "Sample2D writes dst..dst+4");

    let ret = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::ReturnVec4 { src: 3 }],
        num_regs: 6,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(verify(&ret).is_err(), "ReturnVec4 reads src..src+4");

    let indexed = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::LoadRegIndexed {
            dst: 0,
            base: 4,
            idx: 0,
            stride: 2,
            len: 2,
        }],
        num_regs: 6,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(
        verify(&indexed).is_err(),
        "an indexed range must stay in bounds"
    );
}

#[test]
pub(super) fn rejects_out_of_bounds_jump_targets() {
    let shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::Jump { target: 100 }],
        num_regs: 1,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(
        verify(&shader).is_err(),
        "jump target 100 is past the program"
    );
}

#[test]
pub(super) fn rejects_backward_targets_on_forward_only_ops() {
    // Only `Jump` and `LoopEnd` may point backward. An optimizer bug that turned a forward
    // skip into a back edge would otherwise loop uncounted in the VM.
    let if_cmp = compiled(
        vec![
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 0,
                skip: 0,
            },
            Op::MaskPop,
        ],
        1,
        Vec::new(),
    );
    assert!(
        verify(&if_cmp).is_err(),
        "a backward IfCmp skip must be rejected"
    );

    let loop_push = compiled(
        vec![Op::LoopPush { cond: 0, exit: 0 }, Op::LoopEnd { target: 0 }],
        1,
        Vec::new(),
    );
    assert!(
        verify(&loop_push).is_err(),
        "a backward LoopPush exit must be rejected"
    );

    // Negative control: the same shapes are legal when the skip is strictly forward, and a
    // `LoopEnd` back edge stays legal.
    let forward = compiled(
        vec![
            Op::LoopLt {
                a: 0,
                b: 1,
                exit: 3,
            },
            Op::Add { dst: 0, a: 0, b: 1 },
            Op::LoopEnd { target: 0 },
            Op::Mov { dst: 0, src: 0 },
        ],
        2,
        Vec::new(),
    );
    verify(&forward).expect("a forward exit and a backward LoopEnd are legal");
}

#[test]
pub(super) fn shader_ids_are_unique_nonzero_and_monotonic() {
    let first = super::next_shader_id();
    let second = super::next_shader_id();
    assert!(first != 0 && second != 0, "ids never start at zero");
    assert!(second > first, "{first} then {second}");
    let a = optimize_and_verify(frag(stores(0), 4, vec![(0, 1.0)], Vec::new())).expect("compiles");
    let b = optimize_and_verify(frag(stores(0), 4, vec![(0, 1.0)], Vec::new())).expect("compiles");
    assert!(
        a.id != 0 && b.id != 0 && a.id != b.id,
        "{} vs {}",
        a.id,
        b.id
    );
}

#[test]
pub(super) fn integer_bitwise_shader_matches_glsl_semantics() {
    // The frontend lowers `&`/`|`/`^` to `BitBin` and `~x` to `x ^ -1`, so the VM must see
    // integer lanes: `6&3`, `6|3`, `6^3`, `~5` reach the output as 2, 7, 5 and -6.
    let vs = concat!(
        "#version 300 es\n",
        "precision highp float;\n",
        "in vec2 p;\n",
        "void main(){gl_Position=vec4(p,0.0,1.0);}"
    );
    let fs = concat!(
        "#version 300 es\n",
        "precision highp float;\n",
        "precision highp int;\n",
        "out vec4 o;\n",
        "void main(){int a=6;int b=3;int u=5;\n",
        "o=vec4(float(a&b),float(a|b),float(a^b),float(~u));}"
    );
    let program = crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl2, &[])
        .expect("the bitwise shader compiles");
    let (out, _) = run_fragment(&program.fs, &[], &[], Lane16::all_ones());
    for (c, want) in [2.0f32, 7.0, 5.0, -6.0].into_iter().enumerate() {
        assert_eq!(out[0][c].to_array(), [want; 16], "channel {c}");
    }
}

#[test]
pub(super) fn rejects_mask_stack_overflow_and_underflow() {
    let mut ops = vec![Op::MaskPush { cond: 0, skip: 64 }; 64];
    ops.push(Op::MaskPop);
    let overflow = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs: 1,
        const_inits: vec![(0, 1.0)],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(
        verify(&overflow).is_err(),
        "64 nested pushes must be rejected"
    );

    let underflow = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![Op::MaskPop],
        num_regs: 1,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    assert!(
        verify(&underflow).is_err(),
        "a bare mask pop must be rejected"
    );
}

/// The rasterizer batches line fragments on this flag, so it must describe the original body
/// and survive `compact_for_program` lowering `ops` away.
#[test]
pub(super) fn reflection_flags_quad_neighbour_reads_across_compaction() {
    let mut dx_ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::DfDx { dst: 1, src: 0 },
    ];
    dx_ops.extend(stores(1));
    let dx = optimize_and_verify(frag(dx_ops, 8, Vec::new(), Vec::new())).expect("compiles");
    assert!(
        dx.reflection.needs_quad_neighbours,
        "dFdx reads neighbouring lanes"
    );
    assert!(
        dx.ops.iter().any(|op| matches!(op, Op::DfDx { .. })),
        "dFdx survives the passes"
    );
    let mut dx_compact = dx.clone();
    dx_compact.compact_for_program();
    assert!(
        dx_compact.reflection.needs_quad_neighbours,
        "compaction keeps the dFdx flag"
    );

    let mut sample_ops = vec![
        Op::LoadInput { dst: 0, slot: 2 },
        Op::LoadInput { dst: 1, slot: 3 },
        Op::Sample2D {
            dst: 2,
            sampler: 0,
            u: 0,
            v: 1,
        },
    ];
    sample_ops.extend(stores(2));
    let sampled =
        optimize_and_verify(frag(sample_ops, 8, Vec::new(), Vec::new())).expect("compiles");
    assert!(
        sampled.reflection.needs_quad_neighbours,
        "texture2D derives its LOD from lanes"
    );
    let mut sampled_compact = sampled.clone();
    sampled_compact.compact_for_program();
    assert!(
        sampled_compact.fast_ops.is_some(),
        "the sampler program lowers"
    );
    assert!(
        sampled_compact.ops.is_empty(),
        "lowering drops the wide stream"
    );
    assert!(
        sampled_compact.reflection.needs_quad_neighbours,
        "lowering keeps the texture2D flag"
    );

    // Explicit-LOD sampling and `texelFetch` read no neighbouring lanes.
    let mut lod_ops = vec![
        Op::LoadInput { dst: 0, slot: 2 },
        Op::LoadInput { dst: 1, slot: 3 },
        Op::Sample2DLod {
            dst: 2,
            sampler: 0,
            u: 0,
            v: 1,
            lod: 4,
        },
        Op::TexelFetch2D {
            dst: 6,
            sampler: 1,
            x: 0,
            y: 1,
            lod: 4,
        },
    ];
    lod_ops.extend(stores(6));
    let explicit =
        optimize_and_verify(frag(lod_ops, 12, Vec::new(), vec![(4, 0)])).expect("compiles");
    assert!(
        explicit
            .ops
            .iter()
            .any(|op| matches!(op, Op::Sample2DLod { .. } | Op::TexelFetch2D { .. })),
        "both explicit lookups survive the passes"
    );
    assert!(
        !explicit.reflection.needs_quad_neighbours,
        "explicit lookups read no lanes"
    );

    let color = vec![(0, 1.0), (1, 2.0), (2, 3.0), (3, 4.0)];
    let plain = optimize_and_verify(frag(stores(0), 4, color, Vec::new())).expect("compiles");
    assert!(
        !plain.reflection.needs_quad_neighbours,
        "pure ALU reads no neighbouring lanes"
    );
}

#[test]
pub(super) fn classifies_trivial_fragment_shaders() {
    let consts = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
    let constant = optimize_and_verify(frag(stores(0), 4, consts, Vec::new())).expect("compiles");
    assert_eq!(
        constant.reflection.trivial,
        Some(TrivialFragment::ConstantColor([
            0.25f32.to_bits(),
            0.5f32.to_bits(),
            0.75f32.to_bits(),
            1.0f32.to_bits()
        ]))
    );

    let uniforms = vec![(0, 4), (1, 5), (2, 6), (3, 7)];
    let uniform = optimize_and_verify(frag(stores(0), 4, Vec::new(), uniforms)).expect("compiles");
    assert_eq!(
        uniform.reflection.trivial,
        Some(TrivialFragment::UniformColor { uniform_offset: 4 })
    );

    let mut varying_ops = (0..4u16)
        .map(|s| Op::LoadInput {
            dst: s,
            slot: s + 8,
        })
        .collect::<Vec<_>>();
    varying_ops.extend(stores(0));
    let varying =
        optimize_and_verify(frag(varying_ops, 4, Vec::new(), Vec::new())).expect("compiles");
    assert_eq!(
        varying.reflection.trivial,
        Some(TrivialFragment::VaryingColor { varying_slot: 8 })
    );

    let mut sampled_ops = vec![
        Op::LoadInput { dst: 0, slot: 2 },
        Op::LoadInput { dst: 1, slot: 3 },
        Op::Sample2D {
            dst: 2,
            sampler: 3,
            u: 0,
            v: 1,
        },
    ];
    sampled_ops.extend(stores(2));
    let sampled =
        optimize_and_verify(frag(sampled_ops, 6, Vec::new(), Vec::new())).expect("compiles");
    assert_eq!(
        sampled.reflection.trivial,
        Some(TrivialFragment::Sampled2D {
            sampler_slot: 3,
            uv_varying_slot: 2
        })
    );

    let reflection = ShaderReflection {
        uses_discard: true,
        ..Default::default()
    };
    let discarding = RawShader {
        stage: ShaderStage::Fragment,
        ops: stores(0),
        num_regs: 4,
        const_inits: vec![(0, 1.0), (1, 0.0), (2, 0.0), (3, 1.0)],
        uniform_inits: Vec::new(),
        one_reg: 0,
        reflection,
    };
    let discarding = optimize_and_verify(discarding).expect("compiles");
    assert_eq!(discarding.reflection.trivial, None);
}

#[test]
pub(super) fn classifies_shaders_that_end_in_return_vec4() {
    let ret = vec![Op::ReturnVec4 { src: 0 }];
    let consts = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
    let constant = optimize_and_verify(frag(ret.clone(), 4, consts, Vec::new())).expect("compiles");
    assert_eq!(
        constant.reflection.trivial,
        Some(TrivialFragment::ConstantColor([
            0.25f32.to_bits(),
            0.5f32.to_bits(),
            0.75f32.to_bits(),
            1.0f32.to_bits()
        ]))
    );

    let uniforms = vec![(0, 4), (1, 5), (2, 6), (3, 7)];
    let uniform =
        optimize_and_verify(frag(ret.clone(), 4, Vec::new(), uniforms)).expect("compiles");
    assert_eq!(
        uniform.reflection.trivial,
        Some(TrivialFragment::UniformColor { uniform_offset: 4 })
    );

    let mut varying_ops = (0..4u16)
        .map(|s| Op::LoadInput {
            dst: s,
            slot: s + 8,
        })
        .collect::<Vec<_>>();
    varying_ops.extend(ret);
    let varying =
        optimize_and_verify(frag(varying_ops, 4, Vec::new(), Vec::new())).expect("compiles");
    assert_eq!(
        varying.reflection.trivial,
        Some(TrivialFragment::VaryingColor { varying_slot: 8 })
    );

    let sampled_ops = vec![
        Op::LoadInput { dst: 0, slot: 2 },
        Op::LoadInput { dst: 1, slot: 3 },
        Op::Sample2D {
            dst: 2,
            sampler: 3,
            u: 0,
            v: 1,
        },
        Op::ReturnVec4 { src: 2 },
    ];
    let sampled =
        optimize_and_verify(frag(sampled_ops, 6, Vec::new(), Vec::new())).expect("compiles");
    assert_eq!(
        sampled.reflection.trivial,
        Some(TrivialFragment::Sampled2D {
            sampler_slot: 3,
            uv_varying_slot: 2
        })
    );
}

#[test]
pub(super) fn control_flow_keeps_a_return_vec4_shader_off_the_fast_path() {
    // `if (c) discard;` then `gl_FragColor = vec4(0.25, 0.5, 0.75, 1.0)`.
    let color = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
    let mut discarding = vec![
        Op::Lt { dst: 4, a: 0, b: 5 },
        Op::MaskPush { cond: 4, skip: 4 },
        Op::Discard,
        Op::MaskPop,
    ];
    discarding.push(Op::ReturnVec4 { src: 0 });
    let mut consts = color.clone();
    consts.push((5, 2.0));
    let discarding =
        optimize_and_verify(frag(discarding, 6, consts, Vec::new())).expect("compiles");
    assert_eq!(discarding.reflection.trivial, None);

    // `if (c) out.g = out.b;` then the same store.
    let mut branched = vec![
        Op::Lt { dst: 4, a: 0, b: 5 },
        Op::MaskPush { cond: 4, skip: 4 },
        Op::MaskedMov { dst: 1, src: 2 },
        Op::MaskPop,
    ];
    branched.push(Op::ReturnVec4 { src: 0 });
    let mut consts = color;
    consts.push((5, 2.0));
    let branched = optimize_and_verify(frag(branched, 6, consts, Vec::new())).expect("compiles");
    assert_eq!(branched.reflection.trivial, None);
}

#[test]
pub(super) fn reflection_records_the_loaded_builtins() {
    let color = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 1.0)];
    let plain = optimize_and_verify(frag(stores(0), 4, color, Vec::new())).expect("compiles");
    assert_eq!(plain.reflection.builtin_mask, 0);

    let mut ops = vec![Op::LoadBuiltin {
        dst: 0,
        id: builtin_id::FRAG_COORD_X,
    }];
    ops.extend(stores(0));
    let loaded = optimize_and_verify(frag(ops, 4, Vec::new(), Vec::new())).expect("compiles");
    assert_ne!(
        loaded.reflection.builtin_mask & (1u16 << builtin_id::FRAG_COORD_X),
        0
    );
    assert_eq!(loaded.reflection.builtin_mask.count_ones(), 1);
}

#[test]
pub(super) fn fuses_flag_clearing_ifs_into_exit_ops() {
    let zero = [true];
    let with_gate = vec![
        Op::MaskPush { cond: 0, skip: 2 },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskPop,
        Op::MaskPush { cond: 3, skip: 9 },
    ];
    let fused = super::fuse_exits(with_gate, &zero);
    assert!(
        matches!(
            fused.as_slice(),
            [Op::ExitIf {
                cond: 0,
                flag: 3,
                skip: 9
            }]
        ),
        "{fused:?}"
    );

    let without_gate = vec![
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskPop,
        Op::MaskPush { cond: 3, skip: 9 },
    ];
    let fused = super::fuse_exits(without_gate, &zero);
    assert!(
        matches!(fused.as_slice(), [Op::EndIfExit { flag: 3, skip: 9 }]),
        "{fused:?}"
    );
}

#[test]
pub(super) fn cse_reuses_a_duplicate_expression_in_a_block() {
    let mut ops = vec![
        Op::Add { dst: 2, a: 0, b: 1 },
        Op::Mul { dst: 3, a: 2, b: 1 },
        Op::Add { dst: 4, a: 0, b: 1 },
        Op::Add { dst: 7, a: 1, b: 0 },
        Op::Sub { dst: 5, a: 0, b: 1 },
        Op::Sub { dst: 6, a: 1, b: 0 },
    ];
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    assert!(matches!(ops[2], Op::Mov { dst: 4, src: 2 }), "{:?}", ops[2]);
    assert!(matches!(ops[3], Op::Mov { dst: 7, src: 2 }), "{:?}", ops[3]);
    assert!(
        matches!(ops[5], Op::Sub { dst: 6, a: 1, b: 0 }),
        "{:?}",
        ops[5]
    );
}

#[test]
pub(super) fn vectorizer_refuses_overlapping_self_moves() {
    let aliasing = vec![Op::Mov { dst: 1, src: 0 }, Op::Mov { dst: 2, src: 1 }];
    assert_eq!(super::vectorize_runs(&aliasing).len(), 2);
}

#[test]
pub(super) fn fuses_comparisons_into_control_flow() {
    let fused = super::fuse_pair(
        Op::Ge { dst: 2, a: 0, b: 1 },
        Op::ExitIf {
            cond: 2,
            flag: 3,
            skip: 9,
        },
        &[1; 8],
    );
    assert!(
        matches!(
            fused,
            Some(Op::ExitIfCmp {
                op: CmpOp::Ge,
                a: 0,
                b: 1,
                flag: 3,
                skip: 9
            })
        ),
        "{fused:?}"
    );
}

#[test]
pub(super) fn folds_constant_arithmetic_into_a_constant_move() {
    // t = 2 + 3; out = t + varying.x
    let mut body = vec![
        Op::Add { dst: 8, a: 5, b: 6 },
        Op::Add {
            dst: 10,
            a: 8,
            b: 1,
        },
        Op::Mov { dst: 11, src: 7 },
        Op::Mov { dst: 12, src: 7 },
        Op::Mov { dst: 13, src: 7 },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        14,
        vec![(5, 2.0), (6, 3.0), (7, 0.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.const_inits.iter().any(|&(_, v)| v == 5.0),
        "2 + 3 should become a 5.0 draw constant: {:?}",
        optimized.const_inits
    );
}

#[test]
pub(super) fn applies_fast_math_identities() {
    // out = (x + 0) * 1; y = (x * 0); z = x / 1; w = x - 0
    let mut body = vec![
        Op::Add {
            dst: 10,
            a: 1,
            b: 7,
        },
        Op::Mul {
            dst: 11,
            a: 2,
            b: 8,
        },
        Op::Mul {
            dst: 12,
            a: 3,
            b: 7,
        },
        Op::Div {
            dst: 13,
            a: 4,
            b: 8,
        },
        Op::Sub {
            dst: 14,
            a: 1,
            b: 7,
        },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        20,
        vec![(7, 0.0), (8, 1.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.ops.iter().all(|op| !matches!(
            op,
            Op::Add { .. } | Op::Sub { .. } | Op::Mul { .. } | Op::Div { .. }
        )),
        "every identity op should fold to a move: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn never_folds_a_register_written_more_than_once() {
    // Loop induction: `i = 0; while (i < 3) { i = i + 1; }` must not fold `i`.
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::LoopLt {
            a: 10,
            b: 6,
            exit: 13,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 8 },
        Op::Mov { dst: 20, src: 10 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 3.0), (7, 0.0)],
        Vec::new(),
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn if_convert_rewrites_a_tiny_branch_into_selects() {
    let ops = vec![
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip: 3 },
        Op::MaskedMov { dst: 3, src: 4 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let converted = convert(&ops);
    assert!(
        matches!(
            converted.as_slice(),
            [
                Op::Lt { .. },
                Op::Select {
                    dst: 3,
                    cond: 1,
                    t: 4,
                    f: 3
                },
                Op::StoreOutput { .. }
            ]
        ),
        "{converted:?}"
    );
}

#[test]
pub(super) fn if_convert_refuses_an_if_nested_in_another_mask() {
    // if (a) { if (b) { dst = src; } } must keep the inner mask, or the outer lanes leak.
    let ops = vec![
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip: 6 },
        Op::Lt { dst: 3, a: 0, b: 2 },
        Op::MaskPush { cond: 3, skip: 5 },
        Op::MaskedMov { dst: 5, src: 4 },
        Op::MaskPop,
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 5 },
    ];
    let converted = convert(&ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 3, .. })),
        "the nested if must stay a mask: {converted:?}"
    );
}

#[test]
pub(super) fn if_convert_converts_a_loop_local_if() {
    // for (i...) { t = x; if (c) { t = y; } acc += t; } with `t` read only inside the loop.
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 9 },
        Op::Mov { dst: 4, src: 0 },
        Op::Lt { dst: 5, a: 0, b: 6 },
        Op::MaskPush { cond: 5, skip: 5 },
        Op::MaskedMov { dst: 4, src: 7 },
        Op::MaskPop,
        Op::MaskedAdd { dst: 3, a: 3, b: 4 },
        Op::MaskedAdd { dst: 2, a: 2, b: 8 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 3 },
    ];
    let converted = convert(&ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::Select { cond: 5, .. })),
        "the loop-local if should become a Select: {converted:?}"
    );
    assert!(
        !converted
            .iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
        "the MaskPush should be gone: {converted:?}"
    );
}

#[test]
pub(super) fn if_convert_refuses_a_loop_local_if_read_after_the_loop() {
    // Same loop, but `t` is read after `LoopEnd`, so exited lanes would observe the clobber.
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 9 },
        Op::Mov { dst: 4, src: 0 },
        Op::Lt { dst: 5, a: 0, b: 6 },
        Op::MaskPush { cond: 5, skip: 5 },
        Op::MaskedMov { dst: 4, src: 7 },
        Op::MaskPop,
        Op::MaskedAdd { dst: 3, a: 3, b: 4 },
        Op::MaskedAdd { dst: 2, a: 2, b: 8 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 4 },
    ];
    let converted = convert(&ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
        "the if must stay a mask when its dst escapes the loop: {converted:?}"
    );
}

#[test]
pub(super) fn if_convert_inside_a_loop_matches_the_unoptimized_shader() {
    // for (i = 0; i < fx; i++) { t = fx; if (t < 8) { t = 2; } acc += t; }
    // `fx` diverges per lane, so lanes leave the loop after different iteration counts.
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 11, src: 7 },
        Op::Mov { dst: 14, src: 0 },
        Op::LoopLt {
            a: 10,
            b: 14,
            exit: 17,
        },
        Op::Mov { dst: 12, src: 0 },
        Op::Lt {
            dst: 13,
            a: 12,
            b: 6,
        },
        Op::MaskPush { cond: 13, skip: 13 },
        Op::MaskedMov { dst: 12, src: 8 },
        Op::MaskPop,
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 12,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 9,
        },
        Op::LoopEnd { target: 8 },
        Op::Mov { dst: 20, src: 11 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(6, 8.0), (7, 0.0), (8, 2.0), (9, 1.0)],
        Vec::new(),
    );
    let converted = convert(&raw.ops);
    assert!(
        converted.iter().any(|op| matches!(op, Op::Select { .. })),
        "the loop-local if should convert: {converted:?}"
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn if_convert_refuses_a_loop_local_if_feeding_an_unmasked_write() {
    // for (i < fx) { t = fx; if (t < 8) t = 2; u = t + 1; i++; } out = u;
    // `u` is read after the loop, so an exited lane must keep its own `t`, not the Select's.
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 14, src: 0 },
        Op::LoopLt {
            a: 10,
            b: 14,
            exit: 16,
        },
        Op::Mov { dst: 12, src: 0 },
        Op::Lt {
            dst: 13,
            a: 12,
            b: 6,
        },
        Op::MaskPush { cond: 13, skip: 12 },
        Op::MaskedMov { dst: 12, src: 8 },
        Op::MaskPop,
        Op::Add {
            dst: 15,
            a: 12,
            b: 9,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 9,
        },
        Op::LoopEnd { target: 7 },
        Op::Mov { dst: 20, src: 15 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(6, 8.0), (7, 0.0), (8, 2.0), (9, 1.0)],
        Vec::new(),
    );
    let converted = convert(&raw.ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 13, .. })),
        "the if must stay a mask when an unmasked op reads its dst: {converted:?}"
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn if_convert_refuses_a_loop_local_if_feeding_a_sample() {
    // for (i...) { t = x; if (c) t = y; s = texture2D(tex, t); acc += s; }
    // A sampler derives mip LOD across the 2x2 quad, so an exited lane's `t` would leak.
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 10 },
        Op::Mov { dst: 4, src: 0 },
        Op::Lt { dst: 5, a: 0, b: 6 },
        Op::MaskPush { cond: 5, skip: 5 },
        Op::MaskedMov { dst: 4, src: 7 },
        Op::MaskPop,
        Op::Sample2D {
            dst: 8,
            sampler: 0,
            u: 4,
            v: 4,
        },
        Op::MaskedAdd { dst: 2, a: 2, b: 8 },
        Op::MaskedAdd { dst: 3, a: 3, b: 9 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 2 },
    ];
    let converted = convert(&ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
        "a tainted register feeding a sampler must stay masked: {converted:?}"
    );
}

#[test]
pub(super) fn if_convert_fires_on_compiled_glsl() {
    let vs = "attribute vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = r#"
            precision mediump float;
            void main() {
                float c = 0.25;
                if (gl_FragCoord.x > 0.5) { c = 0.75; }
                gl_FragColor = vec4(c, c, c, 1.0);
            }
        "#;
    let program = crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl1, &[])
        .expect("compiles");
    assert!(
        program
            .fs
            .ops
            .iter()
            .any(|op| matches!(op, Op::Select { .. })),
        "the tiny if should lower to a Select: {:?}",
        program.fs.ops
    );
}

#[test]
pub(super) fn prunes_dead_uniform_and_const_inits() {
    // 21 uniforms with one live: the 20 dead ones must not pin a register each.
    let mut ops = vec![
        Op::LoadInput { dst: 21, slot: 0 },
        Op::LoadInput { dst: 22, slot: 1 },
        Op::LoadInput { dst: 23, slot: 2 },
    ];
    ops.extend(stores(20));
    let uniforms: Vec<(u16, u16)> = (0..21u16).map(|r| (r, r)).collect();
    let mut values = [0.0f32; 21];
    values[20] = 0.5;
    let raw = frag(ops, 24, Vec::new(), uniforms);
    let optimized = differential(raw, &values, &varyings(), Lane16::all_ones(), None);
    assert_eq!(
        optimized.uniform_inits.len(),
        1,
        "{:?}",
        optimized.uniform_inits
    );
    assert!(
        optimized.num_regs <= 8,
        "dead uniforms pinned {} registers",
        optimized.num_regs
    );

    // 20 dead constants plus four live consecutive uniforms still classify as a color.
    let consts: Vec<(u16, f32)> = (0..20u16).map(|r| (r, r as f32 + 1.0)).collect();
    let uniforms: Vec<(u16, u16)> = (0..4u16).map(|k| (20 + k, 3 + k)).collect();
    let raw = frag(stores(20), 24, consts, uniforms);
    let optimized = differential(
        raw,
        &[0.0, 0.0, 0.0, 0.1, 0.2, 0.3, 0.4],
        &varyings(),
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized.const_inits.is_empty(),
        "{:?}",
        optimized.const_inits
    );
    assert_eq!(
        optimized.reflection.trivial,
        Some(TrivialFragment::UniformColor { uniform_offset: 3 })
    );
    assert!(
        optimized.num_regs <= 8,
        "dead constants pinned {} registers",
        optimized.num_regs
    );
}

#[test]
pub(super) fn propagates_cross_block_copies_and_coalesces_moves() {
    // t = v0 * u0; out.g = t + 1; s = t; if (v0 < 3) out.r = s else out.r = 1;
    // u = v0 < 3 ? 1 : 3; w = u; out.a = v1 < 3 ? 1 : 0.
    // Both conditions diverge across lanes, and both copies are read only across a merge.
    let mut body = vec![
        Op::Mul {
            dst: 13,
            a: 1,
            b: 8,
        },
        Op::Add {
            dst: 21,
            a: 13,
            b: 6,
        },
        Op::Mov { dst: 15, src: 13 },
        Op::Lt {
            dst: 12,
            a: 1,
            b: 5,
        },
        Op::MaskPush { cond: 12, skip: 15 },
        Op::MaskedMov { dst: 20, src: 15 },
        Op::MaskedMov { dst: 14, src: 6 },
        Op::MaskElse { skip: 15 },
        Op::MaskedMov { dst: 20, src: 6 },
        Op::MaskedMov { dst: 14, src: 5 },
        Op::MaskPop,
        Op::Mov { dst: 22, src: 14 },
        Op::Lt {
            dst: 17,
            a: 2,
            b: 5,
        },
        Op::MaskPush { cond: 17, skip: 22 },
        Op::MaskedMov { dst: 23, src: 13 },
        Op::MaskElse { skip: 22 },
        Op::MaskedMov { dst: 23, src: 7 },
        Op::MaskPop,
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 3.0), (6, 1.0), (7, 0.0)],
        vec![(8, 0)],
    );
    let before = raw
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Mov { .. }))
        .count();
    let optimized = differential(raw, &[0.25], &varyings(), Lane16::all_ones(), None);
    let after = optimized
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Mov { .. }))
        .count();
    assert_eq!(after, 0, "copies should collapse: {:?}", optimized.ops);
    assert_eq!(before, 2, "the input declares two copies");
}

#[test]
pub(super) fn keeps_a_copy_of_a_value_a_loop_later_mutates() {
    // t = acc; for (i = 0; i < 3; i++) acc += 1; out.rg = t + 1, t.
    // Propagating `acc` into `t` would read the mutated value after the loop.
    let mut body = vec![
        Op::LoadInput { dst: 10, slot: 0 },
        Op::Mov { dst: 11, src: 10 },
        Op::Mov { dst: 12, src: 7 },
        Op::LoopLt {
            a: 12,
            b: 5,
            exit: 12,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 6,
        },
        Op::MaskedAdd {
            dst: 12,
            a: 12,
            b: 6,
        },
        Op::LoopEnd { target: 8 },
        Op::Add {
            dst: 20,
            a: 11,
            b: 6,
        },
        Op::Mov { dst: 21, src: 11 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 3.0), (6, 1.0), (7, 0.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    let (out, _) = run_fragment(&optimized, &[], &varyings(), Lane16::all_ones());
    for i in 0..16 {
        let t = i as f32 * 0.5;
        assert_eq!(out[0][0].to_array()[i], t + 1.0, "lane {i} red");
        assert_eq!(out[0][1].to_array()[i], t, "lane {i} green");
    }
}

#[test]
pub(super) fn dedupe_setup_ops_reuses_duplicate_expressions_and_copies() {
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![
            Op::Add {
                dst: 10,
                a: 0,
                b: 1,
            },
            Op::Add {
                dst: 11,
                a: 0,
                b: 1,
            },
            Op::Mov { dst: 12, src: 10 },
        ],
        ops: vec![
            Op::StoreOutput { slot: 0, src: 11 },
            Op::StoreOutput { slot: 1, src: 12 },
        ],
        num_regs: 13,
        const_inits: Vec::new(),
        uniform_inits: vec![(0, 0), (1, 1)],
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.setup_ops.len(), 1, "{:?}", shader.setup_ops);
    assert!(
        matches!(shader.setup_ops[0], Op::Add { dst: 10, .. }),
        "{:?}",
        shader.setup_ops
    );
    assert!(shader
        .ops
        .iter()
        .all(|op| matches!(op, Op::StoreOutput { src: 10, .. })));

    // A source that `ops` overwrites later must keep its own setup copy.
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![Op::Mov { dst: 10, src: 20 }],
        ops: vec![
            Op::Mov { dst: 20, src: 0 },
            Op::StoreOutput { slot: 0, src: 10 },
        ],
        num_regs: 21,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.setup_ops.len(), 1, "{:?}", shader.setup_ops);
    assert!(shader
        .ops
        .iter()
        .any(|op| matches!(op, Op::StoreOutput { src: 10, .. })));

    // A source a later setup op rewrites must keep its own setup copy too.
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![Op::Mov { dst: 10, src: 20 }, Op::Mov { dst: 20, src: 0 }],
        ops: vec![Op::StoreOutput { slot: 0, src: 10 }],
        num_regs: 21,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::dedupe_setup_ops(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.setup_ops.len(), 2, "{:?}", shader.setup_ops);
}

pub(super) fn compare_batches(
    plain: &CompiledShader,
    optimized: &CompiledShader,
    uniforms: &[f32],
) {
    let mut a = ShaderVm::new();
    let mut b = ShaderVm::new();
    a.init_draw(plain, uniforms, &NullSampler);
    b.init_draw(optimized, uniforms, &NullSampler);
    for batch in 0..3 {
        let inputs = [lanes(|i| i as f32 + batch as f32)];
        let mut x = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut y = x;
        let args = (&NullSampler, &frag_builtins(), &inputs, Lane16::all_ones());
        let am = a.exec_fragment(plain, uniforms, args.0, args.1, args.2, args.3, &mut x);
        let bm = b.exec_fragment(optimized, uniforms, args.0, args.1, args.2, args.3, &mut y);
        assert_eq!(bits(am), bits(bm));
        for slot in 0..MAX_MRT_OUTPUTS {
            for channel in 0..4 {
                assert_eq!(
                    bits(x[slot][channel]),
                    bits(y[slot][channel]),
                    "batch {batch}"
                );
            }
        }
    }
}

#[test]
pub(super) fn setup_ops_const_fold_and_cse_shrink_regs() {
    let plain = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![
            Op::Sin { dst: 4, src: 0 },
            Op::Div { dst: 5, a: 4, b: 1 },
            Op::Mul { dst: 6, a: 5, b: 1 },
            Op::Add { dst: 7, a: 6, b: 2 },
            Op::Add { dst: 8, a: 6, b: 2 },
        ],
        ops: vec![
            Op::StoreOutput { slot: 0, src: 7 },
            Op::StoreOutput { slot: 1, src: 8 },
        ],
        num_regs: 9,
        const_inits: vec![(0, 0.7), (1, 3.0)],
        uniform_inits: vec![(2, 0)],
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut optimized = plain.clone();
    super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
    super::allocate_registers(&mut optimized);
    assert_eq!(optimized.setup_ops.len(), 1);
    assert!(optimized.num_regs < plain.num_regs);
    compare_batches(&plain, &optimized, &[0.3]);
}

#[test]
pub(super) fn setup_ops_dead_temps_reused_by_body_across_multiple_batches() {
    let mut setup_ops = Vec::new();
    for i in 0..20 {
        setup_ops.push(Op::Add {
            dst: 2 + i,
            a: if i == 0 { 0 } else { 1 + i },
            b: 1,
        });
    }
    setup_ops.push(Op::Mul {
        dst: 22,
        a: 21,
        b: 1,
    });
    let plain = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops,
        ops: vec![
            Op::LoadInput { dst: 23, slot: 0 },
            Op::Add {
                dst: 24,
                a: 23,
                b: 21,
            },
            Op::Mul {
                dst: 25,
                a: 24,
                b: 22,
            },
            Op::StoreOutput { slot: 0, src: 25 },
        ],
        num_regs: 26,
        const_inits: Vec::new(),
        uniform_inits: vec![(0, 0), (1, 1)],
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut optimized = plain.clone();
    super::allocate_registers(&mut optimized);
    assert!(optimized.num_regs < 10, "{}", optimized.num_regs);
    compare_batches(&plain, &optimized, &[0.5, 1.25]);
}

#[test]
pub(super) fn setup_folding_respects_initialization_order() {
    let plain = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![Op::Add { dst: 2, a: 0, b: 1 }],
        ops: vec![Op::StoreOutput { slot: 0, src: 2 }],
        num_regs: 3,
        const_inits: vec![(0, 1.0), (0, 2.0), (1, 3.0)],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut optimized = plain.clone();
    super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
    super::allocate_registers(&mut optimized);
    compare_batches(&plain, &optimized, &[]);
}

#[test]
pub(super) fn setup_cse_preserves_min_operand_order_for_signed_zero() {
    let plain = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![
            Op::Min { dst: 2, a: 0, b: 1 },
            Op::Min { dst: 3, a: 1, b: 0 },
        ],
        ops: vec![
            Op::StoreOutput { slot: 0, src: 2 },
            Op::StoreOutput { slot: 1, src: 3 },
        ],
        num_regs: 4,
        const_inits: Vec::new(),
        uniform_inits: vec![(0, 0), (1, 1)],
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut optimized = plain.clone();
    super::optimize_setup_ops(&mut optimized, &mut super::Scratch::default());
    super::allocate_registers(&mut optimized);
    compare_batches(&plain, &optimized, &[0.0, -0.0]);
}

#[test]
pub(super) fn setup_scratch_does_not_overwrite_body_value_from_previous_draw() {
    let plain = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: vec![Op::Add { dst: 1, a: 0, b: 0 }],
        ops: vec![
            Op::StoreOutput { slot: 0, src: 2 },
            Op::Mov { dst: 2, src: 0 },
        ],
        num_regs: 3,
        const_inits: Vec::new(),
        uniform_inits: vec![(0, 0)],
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut optimized = plain.clone();
    super::allocate_registers(&mut optimized);
    let mut a = ShaderVm::new();
    let mut b = ShaderVm::new();
    for uniform in [1.0, 4.0] {
        let values = [uniform];
        a.init_draw(&plain, &values, &NullSampler);
        b.init_draw(&optimized, &values, &NullSampler);
        let mut x = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut y = x;
        a.exec_fragment(
            &plain,
            &values,
            &NullSampler,
            &frag_builtins(),
            &[],
            Lane16::all_ones(),
            &mut x,
        );
        b.exec_fragment(
            &optimized,
            &values,
            &NullSampler,
            &frag_builtins(),
            &[],
            Lane16::all_ones(),
            &mut y,
        );
        assert_eq!(bits(x[0][0]), bits(y[0][0]));
    }
}

#[test]
pub(super) fn deduplicates_repeated_constant_vector_setups() {
    // Eight copies of the same (0, 1, 0) vector, each read by one Dot3.
    let mut body = Vec::new();
    for i in 0..8u16 {
        let base = 10 + i * 3;
        body.push(Op::Mov { dst: base, src: 5 });
        body.push(Op::Mov {
            dst: base + 1,
            src: 6,
        });
        body.push(Op::Mov {
            dst: base + 2,
            src: 7,
        });
        body.push(Op::Dot3 {
            dst: 60 + i,
            a: 1,
            b: base,
        });
        body.push(Op::Add {
            dst: 100,
            a: 100,
            b: 60 + i,
        });
    }
    body.extend(stores(100));
    let raw = frag(
        with_prologue(body),
        110,
        vec![
            (5, 0.0),
            (6, 1.0),
            (7, 0.0),
            (100, 0.0),
            (101, 0.5),
            (102, 0.25),
            (103, 1.0),
        ],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.setup_ops.len() <= 1,
        "setup_ops exploded: {:?}",
        optimized.setup_ops
    );
    assert!(
        optimized.num_regs < 20,
        "registers not deduplicated: {}",
        optimized.num_regs
    );
    assert!(
        optimized
            .ops
            .iter()
            .all(|op| !matches!(op, Op::Dot3 { .. })),
        "the (0, 1, 0) dots should fold: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn drops_dead_stores_in_a_straight_line_block() {
    let ops = vec![
        Op::Mov { dst: 2, src: 0 },
        Op::Mov { dst: 2, src: 1 },
        Op::StoreOutput { slot: 0, src: 2 },
    ];
    let out = super::eliminate_dead_stores(ops, 4, &mut super::Scratch::default());
    assert_eq!(
        out,
        vec![
            Op::Mov { dst: 2, src: 1 },
            Op::StoreOutput { slot: 0, src: 2 }
        ]
    );

    // A read before the overwrite keeps the earlier definition.
    let ops = vec![
        Op::Mov { dst: 2, src: 0 },
        Op::Add { dst: 3, a: 2, b: 1 },
        Op::Mov { dst: 2, src: 1 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    assert_eq!(
        super::eliminate_dead_stores(ops.clone(), 4, &mut super::Scratch::default()),
        ops
    );

    // A masked write reads the old destination, so the earlier definition stays live.
    let ops = vec![
        Op::Mov { dst: 2, src: 0 },
        Op::MaskedMov { dst: 2, src: 1 },
        Op::StoreOutput { slot: 0, src: 2 },
    ];
    assert_eq!(
        super::eliminate_dead_stores(ops.clone(), 4, &mut super::Scratch::default()),
        ops
    );
}

#[test]
pub(super) fn a_copy_the_allocator_makes_redundant_is_dropped() {
    // A product chain whose links die as they are consumed, so allocation hands one slot to
    // all of them. Rewriting a consumed link then leaves a copy the next write overwrites.
    let chain = |dead: bool| {
        let mut body = vec![
            Op::Add {
                dst: 20,
                a: 1,
                b: 2,
            },
            Op::Add {
                dst: 21,
                a: 20,
                b: 3,
            },
            Op::Add {
                dst: 22,
                a: 21,
                b: 4,
            },
        ];
        if dead {
            body.push(Op::Mov { dst: 20, src: 1 });
        }
        body.extend([
            Op::Add {
                dst: 23,
                a: 22,
                b: 1,
            },
            Op::Mul {
                dst: 24,
                a: 23,
                b: 2,
            },
            Op::Mul {
                dst: 25,
                a: 24,
                b: 3,
            },
            Op::Mul {
                dst: 26,
                a: 25,
                b: 4,
            },
            Op::Mov { dst: 40, src: 26 },
            Op::Mov { dst: 41, src: 1 },
            Op::Mov { dst: 42, src: 2 },
            Op::Mov { dst: 43, src: 3 },
        ]);
        body.extend(stores(40));
        frag(with_prologue(body), 44, Vec::new(), Vec::new())
    };
    let dead = differential(chain(true), &[], &varyings(), Lane16::all_ones(), None);
    let clean = differential(chain(false), &[], &varyings(), Lane16::all_ones(), None);
    assert_eq!(
        dead.ops.len(),
        clean.ops.len(),
        "the redundant copy still costs an op: {:?}",
        dead.ops
    );
    // `allocate_registers` gives a dead register's slot to the next value, so the copy's
    // destination is overwritten in its own block; the body must already have been pruned.
    let pruned = super::eliminate_dead_stores(
        dead.ops.clone(),
        dead.num_regs,
        &mut super::Scratch::default(),
    );
    assert_eq!(
        pruned.len(),
        dead.ops.len(),
        "a dead copy survived: {:?}",
        dead.ops
    );
}

#[test]
pub(super) fn eliminates_a_dead_chain_in_one_sweep() {
    let mut ops = vec![Op::Add {
        dst: 10,
        a: 1,
        b: 2,
    }];
    for r in 11..210u16 {
        ops.push(Op::Add {
            dst: r,
            a: r - 1,
            b: 2,
        });
    }
    ops.push(Op::StoreOutput { slot: 0, src: 3 });
    let out = super::eliminate_dead_ops(ops.clone(), 220, &mut super::RegRefs::default());
    assert_eq!(out, vec![Op::StoreOutput { slot: 0, src: 3 }]);

    // Reading the chain's last link keeps every link alive.
    let mut live = ops;
    *live.last_mut().unwrap() = Op::StoreOutput { slot: 0, src: 209 };
    assert_eq!(
        super::eliminate_dead_ops(live.clone(), 220, &mut super::RegRefs::default()),
        live
    );
}

#[test]
pub(super) fn copy_alias_survives_unrelated_writes() {
    let mut ops = vec![Op::Mov { dst: 10, src: 5 }];
    for r in 11..210u16 {
        ops.push(Op::Add {
            dst: r,
            a: r - 1,
            b: 6,
        });
    }
    ops.push(Op::Add {
        dst: 2,
        a: 10,
        b: 6,
    });
    ops.push(Op::StoreOutput { slot: 0, src: 2 });
    super::propagate_copies(&mut ops, &mut super::Scratch::default());
    let dup = ops.len() - 2;
    assert!(matches!(ops[dup], Op::Add { a: 5, .. }), "{:?}", ops[dup]);

    // Writing the source ends the alias, so the later read keeps its own register.
    let mut ops = vec![Op::Mov { dst: 10, src: 5 }];
    for r in 11..210u16 {
        ops.push(Op::Add {
            dst: r,
            a: r - 1,
            b: 6,
        });
    }
    ops.push(Op::Mov { dst: 5, src: 7 });
    ops.push(Op::Add {
        dst: 2,
        a: 10,
        b: 6,
    });
    ops.push(Op::StoreOutput { slot: 0, src: 2 });
    super::propagate_copies(&mut ops, &mut super::Scratch::default());
    let dup = ops.len() - 2;
    assert!(matches!(ops[dup], Op::Add { a: 10, .. }), "{:?}", ops[dup]);
}

#[test]
pub(super) fn cse_keeps_an_expression_available_across_unrelated_writes() {
    let mut ops = vec![Op::Add {
        dst: 10,
        a: 5,
        b: 6,
    }];
    for r in 11..210u16 {
        ops.push(Op::Add {
            dst: r,
            a: r - 1,
            b: 7,
        });
    }
    ops.push(Op::Add { dst: 2, a: 5, b: 6 });
    ops.push(Op::StoreOutput { slot: 0, src: 2 });
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    let dup = ops.len() - 2;
    assert!(
        matches!(ops[dup], Op::Mov { dst: 2, src: 10 }),
        "{:?}",
        ops[dup]
    );

    // A write to an input drops the entry, so the duplicate is recomputed.
    let mut ops = vec![Op::Add {
        dst: 10,
        a: 5,
        b: 6,
    }];
    for r in 11..210u16 {
        ops.push(Op::Add {
            dst: r,
            a: r - 1,
            b: 7,
        });
    }
    ops.push(Op::Mov { dst: 5, src: 8 });
    ops.push(Op::Add { dst: 2, a: 5, b: 6 });
    ops.push(Op::StoreOutput { slot: 0, src: 2 });
    let regs = super::max_reg(&ops);
    super::eliminate_common_subexprs(&mut ops, regs, &mut super::Scratch::default());
    let dup = ops.len() - 2;
    assert!(matches!(ops[dup], Op::Add { dst: 2, .. }), "{:?}", ops[dup]);
}

#[test]
pub(super) fn drops_a_vector_move_overwritten_in_the_same_block() {
    let ops = vec![
        Op::VecMov {
            count: 4,
            dst: 10,
            src: 5,
        },
        Op::VecMov {
            count: 4,
            dst: 10,
            src: 1,
        },
        Op::StoreOutput { slot: 0, src: 10 },
    ];
    let out = super::eliminate_dead_stores(ops, 20, &mut super::Scratch::default());
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(matches!(out[0], Op::VecMov { src: 1, .. }), "{out:?}");
}

#[test]
pub(super) fn if_convert_handles_ifcmp_and_vector_masked_moves() {
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 9 },
        Op::Mov { dst: 4, src: 0 },
        Op::Mov { dst: 5, src: 0 },
        Op::Mov { dst: 6, src: 0 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 7,
            skip: 6,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 4,
            src: 8,
        },
        Op::MaskPop,
        Op::MaskedAdd { dst: 2, a: 2, b: 4 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 2 },
    ];
    let converted = convert(&ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "{converted:?}"
    );
    assert!(
        !converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
        "{converted:?}"
    );
    assert!(
        !converted.iter().any(|op| matches!(op, Op::MaskPush { .. })),
        "{converted:?}"
    );
}

#[test]
pub(super) fn if_convert_refuses_a_vector_if_read_after_the_loop() {
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 10 },
        Op::Mov { dst: 4, src: 0 },
        Op::Mov { dst: 5, src: 0 },
        Op::Mov { dst: 6, src: 0 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 7,
            skip: 6,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 4,
            src: 8,
        },
        Op::MaskPop,
        Op::MaskedAdd { dst: 2, a: 2, b: 4 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 4 },
    ];
    let converted = convert(&ops);
    assert!(
        converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
        "the vector if must stay a mask when its destination escapes: {converted:?}"
    );
}

#[test]
pub(super) fn if_convert_refuses_a_vector_if_without_a_prior_write() {
    let ops = vec![
        Op::LoopPush { cond: 1, exit: 8 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 7,
            skip: 5,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 4,
            src: 8,
        },
        Op::MaskPop,
        Op::MaskedAdd { dst: 2, a: 2, b: 4 },
        Op::LoopEnd { target: 0 },
        Op::Mov { dst: 20, src: 2 },
    ];
    let converted = convert(&ops);
    assert!(
        converted.iter().any(|op| matches!(op, Op::IfCmp { .. })),
        "a destination without a prior unconditional write must stay masked: {converted:?}"
    );
}

#[test]
pub(super) fn ifcmp_loop_conversion_matches_the_unoptimized_shader() {
    // for (i = 0; i < fx; i++) { s = fx; best = fx; if (s > 8.0) best = 2.0; acc += best; }
    // Targets are absolute: `with_prologue` prepends five ops to the body.
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 14, src: 0 },
        Op::LoopLt {
            a: 10,
            b: 14,
            exit: 16,
        },
        Op::Mov { dst: 12, src: 0 },
        Op::Mov { dst: 11, src: 0 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 12,
            b: 6,
            skip: 12,
        },
        Op::MaskedMov { dst: 11, src: 8 },
        Op::MaskPop,
        Op::MaskedAdd {
            dst: 9,
            a: 9,
            b: 11,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 7 },
        Op::Mov { dst: 20, src: 9 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .all(|op| !matches!(op, Op::IfCmp { .. })),
        "the loop-local IfCmp should convert: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Select { .. })),
        "expected a Select: {:?}",
        optimized.ops
    );
}
