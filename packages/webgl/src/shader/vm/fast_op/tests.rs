// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{try_lower, Tag};
use crate::shader::ir::{CmpOp, Op};

/// Adjacent ALU pairs collapse and every jump target follows the fused op indices.
#[test]
fn adjacent_ops_fuse_and_remap_targets() {
    let ops = vec![
        Op::Mul { dst: 1, a: 2, b: 3 },
        Op::Fract { dst: 4, src: 1 },
        Op::Sub { dst: 5, a: 2, b: 3 },
        Op::MulAdd {
            dst: 6,
            a: 5,
            b: 2,
            c: 3,
        },
        Op::ArgDot3 {
            dst: 100,
            dir: 0,
            base: 10,
            score: u16::MAX,
            count: 4,
            cmp: CmpOp::Gt,
        },
        Op::VecFmsubS {
            count: 3,
            dst: 40,
            a: 0,
            s: 2,
            c: 100,
        },
        Op::LoopEnd { target: 0 },
    ];
    let fast = try_lower(&ops).expect("pairs lower");
    let tags: Vec<u8> = fast.iter().map(|op| op.tag()).collect();
    assert_eq!(
        tags,
        vec![
            Tag::MulFract,
            Tag::SubMulAddFast,
            Tag::ArgDot3VecFmsub,
            Tag::LoopEnd
        ]
    );
    assert_eq!(fast[3].imm(), 0);

    // A target on the second op of a pair keeps the pair split so the jump can skip it.
    let ops = vec![
        Op::Mov { dst: 1, src: 0 },
        Op::Mul { dst: 2, a: 1, b: 1 },
        Op::Fract { dst: 3, src: 2 },
        Op::LoopEnd { target: 2 },
    ];
    let fast = try_lower(&ops).expect("split pair lowers");
    let tags: Vec<u8> = fast.iter().map(|op| op.tag()).collect();
    assert_eq!(tags, vec![Tag::Mov, Tag::Mul, Tag::Fract, Tag::LoopEnd]);
    assert_eq!(fast[3].imm(), 2);
}

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{
    CompiledShader, NullSampler, ShaderReflection, ShaderStage, VecUnOp, MAX_MRT_OUTPUTS,
};
use crate::shader::vm::{FragmentBuiltins, ShaderVm};

fn compiled(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> CompiledShader {
    CompiledShader {
        id: 0,
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs,
        const_inits: consts,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        reflection: ShaderReflection::default(),
    }
}

fn test_inputs() -> Vec<Lane16> {
    vec![
        Lane16::from_array(core::array::from_fn(|i| (i as f32) * 0.137 - 0.9)),
        Lane16::from_array(core::array::from_fn(|i| 0.4 - (i as f32) * 0.091)),
        Lane16::zero(),
    ]
}

fn assert_parity_masks(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>, masks: &[Lane16]) {
    let fast = try_lower(&ops).expect("program lowers");
    let mut compacted = compiled(Vec::new(), num_regs, consts.clone());
    compacted.fast_ops = Some(fast);
    let wide = compiled(ops, 300, consts);
    let builtins = FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let inputs = test_inputs();
    for &active in masks {
        let mut out_fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut out_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm_fast = ShaderVm::new();
        let mut vm_wide = ShaderVm::new();
        vm_fast.init_draw(&compacted, &[], &NullSampler);
        vm_wide.init_draw(&wide, &[], &NullSampler);
        let mf = vm_fast.exec_fragment(
            &compacted,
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

fn assert_parity(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) {
    let partial = Lane16([
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::mask_from_bools([false, false, true, true]),
        Lane4::all_ones(),
        Lane4::mask_from_bools([true, true, false, false]),
    ]);
    assert_parity_masks(ops, num_regs, consts, &[Lane16::all_ones(), partial]);
}

fn parity_masks() -> [Lane16; 3] {
    let partial = Lane16([
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::mask_from_bools([false, false, true, true]),
        Lane4::all_ones(),
        Lane4::mask_from_bools([true, true, false, false]),
    ]);
    let dead_quad = Lane16([
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::zero(),
        Lane4::all_ones(),
        Lane4::mask_from_bools([true, true, false, false]),
    ]);
    [Lane16::all_ones(), partial, dead_quad]
}

fn lowered_tags(ops: &[Op]) -> (Vec<u8>, Vec<u16>) {
    let fast = try_lower(ops).expect("program lowers");
    (
        fast.iter().map(|op| op.tag()).collect(),
        fast.iter().map(|op| op.imm()).collect(),
    )
}

/// Each new adjacent-op peephole fuses its exact sequence and stays bit-identical to the wide
/// stream for full and partial lane masks.
#[test]
fn new_fused_ops_lower_and_match_the_wide_stream() {
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 1,
            skip: 4,
        },
        Op::MaskedMov { dst: 2, src: 0 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 2 },
    ];
    let (tags, imms) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::IfCmpMov,
            Tag::MaskPop,
            Tag::StoreOutput
        ]
    );
    assert_eq!(imms[2], 3);
    assert_parity(ops, 8, vec![(2, 7.0)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 1,
            skip: 4,
        },
        Op::MaskedMov { dst: 2, src: 0 },
        Op::MaskElse { skip: 6 },
        Op::MaskedAdd { dst: 3, a: 3, b: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, imms) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::IfCmpMov,
            Tag::MaskElseAddPop,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_eq!(imms[2], 3);
    assert_eq!(imms[3], 4);
    assert_parity(ops, 8, vec![(2, 7.0), (3, 1.5)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mul { dst: 2, a: 0, b: 1 },
        Op::Max { dst: 3, a: 2, b: 1 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::MulMax,
            Tag::StoreOutput
        ]
    );
    assert_parity(ops, 8, Vec::new());

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Lt { dst: 2, a: 0, b: 1 },
        Op::MaskPush { cond: 2, skip: 6 },
        Op::EndIfExit { flag: 2, skip: 6 },
        Op::Mul { dst: 3, a: 0, b: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, imms) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::Lt,
            Tag::MaskPush,
            Tag::EndIfExitMul,
            Tag::MaskPop,
            Tag::StoreOutput,
        ]
    );
    assert_eq!(imms[4], 5);
    assert_parity(ops, 8, vec![(3, 9.0)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Gt { dst: 2, a: 0, b: 1 },
        Op::Gt { dst: 3, a: 1, b: 0 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::GtGt,
            Tag::StoreOutput,
            Tag::StoreOutput
        ]
    );
    assert_parity(ops, 8, Vec::new());

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Gt { dst: 2, a: 0, b: 1 },
        Op::Gt { dst: 4, a: 1, b: 0 },
        Op::Or { dst: 5, a: 2, b: 4 },
        Op::MaskedClearIf { dst: 3, cond: 5 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::GtGt,
            Tag::OrMaskedClearIf,
            Tag::StoreOutput,
        ]
    );
    assert_parity(ops, 8, vec![(3, 3.0)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Gt { dst: 2, a: 0, b: 1 },
        Op::MaskPush { cond: 2, skip: 5 },
        Op::MaskedAdd { dst: 3, a: 3, b: 1 },
        Op::MaskPop,
        Op::MaskedAdd { dst: 4, a: 4, b: 0 },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::Gt,
            Tag::MaskPush,
            Tag::MaskedAdd,
            Tag::MaskPopMaskedAdd,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity(ops, 8, vec![(3, 2.0), (4, 1.0)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Gt { dst: 2, a: 0, b: 1 },
        Op::MaskPush { cond: 2, skip: 7 },
        Op::MaskPop,
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 1,
            b: 0,
            skip: 7,
        },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, imms) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::Gt,
            Tag::MaskPush,
            Tag::MaskPopIfCmp,
            Tag::MaskedMov,
            Tag::MaskPop,
            Tag::StoreOutput,
        ]
    );
    assert_eq!(imms[4], 6);
    assert_parity(ops, 8, vec![(3, 5.0)]);

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Add { dst: 2, a: 0, b: 1 },
        Op::Mul { dst: 3, a: 2, b: 0 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::AddMul,
            Tag::StoreOutput
        ]
    );
    assert_parity(ops, 8, Vec::new());

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::MulAdd {
            dst: 2,
            a: 0,
            b: 1,
            c: 0,
        },
        Op::Sin { dst: 3, src: 2 },
        Op::Mul { dst: 2, a: 3, b: 1 },
        Op::Fract { dst: 3, src: 2 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::MulAddUnaryMulFract,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity(ops, 8, Vec::new());

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::VecFmaddS {
            count: 2,
            dst: 2,
            a: 0,
            s: 1,
            c: 0,
        },
        Op::VecUn {
            op: VecUnOp::Floor,
            count: 2,
            dst: 4,
            src: 2,
        },
        Op::VecUn {
            op: VecUnOp::Fract,
            count: 2,
            dst: 6,
            src: 2,
        },
        Op::StoreOutput { slot: 0, src: 4 },
        Op::StoreOutput { slot: 1, src: 5 },
        Op::StoreOutput { slot: 2, src: 6 },
        Op::StoreOutput { slot: 3, src: 7 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::VecFmaddFloorFract,
            Tag::StoreOutput,
            Tag::StoreOutput,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity(ops, 8, Vec::new());

    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoopLt {
            a: 2,
            b: 3,
            exit: 10,
        },
        Op::Gt { dst: 4, a: 0, b: 1 },
        Op::MaskPush { cond: 4, skip: 7 },
        Op::MaskedMov { dst: 5, src: 0 },
        Op::MaskPop,
        Op::MaskedAdd { dst: 2, a: 2, b: 6 },
        Op::LoopEnd { target: 3 },
        Op::StoreOutput { slot: 0, src: 5 },
        Op::StoreOutput { slot: 1, src: 2 },
    ];
    let (tags, imms) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoopLt,
            Tag::Gt,
            Tag::MaskPushMov,
            Tag::MaskPopMaskedAddLoopEnd,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_eq!(imms[3], 7);
    assert_parity(ops, 8, vec![(3, 4.0), (5, 0.0), (6, 1.0)]);
}

/// A jump target on the second op of a pair or third op of a triple keeps the ops split, and
/// a non-target `MaskElse` keeps its own dispatch.
#[test]
fn new_fusions_respect_jump_targets() {
    let ops = vec![
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 1,
            skip: 1,
        },
        Op::MaskedMov { dst: 2, src: 0 },
        Op::MaskPop,
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(tags, vec![Tag::IfCmp, Tag::MaskedMov, Tag::MaskPop]);

    let ops = vec![
        Op::LoopPush { cond: 0, exit: 3 },
        Op::VecFmaddS {
            count: 2,
            dst: 2,
            a: 0,
            s: 1,
            c: 0,
        },
        Op::VecUn {
            op: VecUnOp::Floor,
            count: 2,
            dst: 4,
            src: 2,
        },
        Op::VecUn {
            op: VecUnOp::Fract,
            count: 2,
            dst: 6,
            src: 2,
        },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![Tag::LoopPush, Tag::VecFmaddS, Tag::VecUn, Tag::VecUn]
    );

    let ops = vec![
        Op::MaskElse { skip: 2 },
        Op::MaskedAdd { dst: 1, a: 1, b: 2 },
        Op::MaskPop,
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(tags, vec![Tag::MaskElse, Tag::MaskedAdd, Tag::MaskPop]);

    // A second jump landing on the `MaskPop` keeps it split from `MaskElseAdd`.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 1,
            skip: 5,
        },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::Jump { target: 7 },
        Op::MaskElse { skip: 7 },
        Op::MaskedAdd { dst: 4, a: 4, b: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::IfCmpMov,
            Tag::Jump,
            Tag::MaskElseAdd,
            Tag::MaskPop,
            Tag::StoreOutput,
        ]
    );
}

/// The per-quad hash path matches the wide stream for distinct and aliased registers, dead
/// quads, and non-sine unary codes.
#[test]
fn sin_mul_fract_matches_wide_for_aliases_and_dead_quads() {
    let mut ops = Vec::new();
    for (dst, slot) in [(0u16, 0u16), (1, 1), (2, 2), (3, 0), (4, 1), (5, 2)] {
        ops.push(Op::LoadInput { dst, slot });
    }
    let pairs = [
        (6u16, 7u16, 3u16), // distinct outputs and scalar
        (8, 8, 3),          // fract destination aliases the muladd destination
        (9, 10, 10),        // scalar aliases the sin/fract destination
        (12, 13, 12),       // scalar aliases the muladd destination
    ];
    for (a, e, k) in pairs {
        ops.push(Op::MulAdd {
            dst: a,
            a: 0,
            b: 1,
            c: 2,
        });
        ops.push(Op::Sin { dst: e, src: a });
        ops.push(Op::Mul { dst: a, a: e, b: k });
        ops.push(Op::Fract { dst: e, src: a });
    }
    ops.push(Op::MulAdd {
        dst: 14,
        a: 0,
        b: 1,
        c: 2,
    });
    ops.push(Op::Cos { dst: 15, src: 14 });
    ops.push(Op::Mul {
        dst: 14,
        a: 15,
        b: 3,
    });
    ops.push(Op::Fract { dst: 15, src: 14 });
    for (slot, src) in [
        (0u16, 6u16),
        (1, 7),
        (2, 8),
        (3, 9),
        (4, 10),
        (5, 12),
        (6, 13),
        (7, 14),
        (8, 15),
    ] {
        ops.push(Op::StoreOutput { slot, src });
    }
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags.iter()
            .filter(|&&t| t == Tag::MulAddUnaryMulFract)
            .count(),
        5
    );
    assert!(!tags.contains(&Tag::UnaryMath) && !tags.contains(&Tag::Fract));
    assert_parity_masks(ops, 32, Vec::new(), &parity_masks());
}

/// Two chained self-seeded scans fuse into `ArgDot3VecFmsub2` and stay bit-identical to the
/// wide stream, including aliased output registers and dead quads.
#[test]
fn arg_dot3_vec_fmsub_pair_fuses_and_matches_wide() {
    let build = |base2: u16, dir2: u16, fdst2: u16, stores: &[(u16, u16)]| {
        let mut ops = Vec::new();
        for k in 0..3u16 {
            ops.push(Op::LoadInput {
                dst: k,
                slot: k % 3,
            });
        }
        for k in 0..12u16 {
            ops.push(Op::LoadInput {
                dst: 30 + k,
                slot: (k + 1) % 3,
            });
        }
        let arg = |dst, dir, base| Op::ArgDot3 {
            dst,
            dir,
            base,
            score: u16::MAX,
            count: 4,
            cmp: CmpOp::Gt,
        };
        ops.push(arg(10, 0, 30));
        ops.push(Op::VecFmsubS {
            count: 3,
            dst: 20,
            a: 0,
            s: 1,
            c: 10,
        });
        ops.push(arg(10, dir2, base2));
        ops.push(Op::VecFmsubS {
            count: 3,
            dst: fdst2,
            a: dir2,
            s: 1,
            c: 10,
        });
        for &(slot, src) in stores {
            ops.push(Op::StoreOutput { slot, src });
        }
        ops
    };
    let stores = [
        (0u16, 10u16),
        (1, 11),
        (2, 12),
        (3, 20),
        (4, 21),
        (5, 22),
        (6, 23),
        (7, 24),
        (8, 25),
    ];
    let ops = build(30, 20, 23, &stores);
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags.iter().filter(|&&t| t == Tag::ArgDot3VecFmsub2).count(),
        1
    );
    assert!(!tags.contains(&Tag::ArgDot3VecFmsub));
    assert_parity_masks(ops, 64, Vec::new(), &parity_masks());

    // A second step whose fmsub destination overwrites the first direction register.
    let alias_stores = [(0, 10), (1, 20), (2, 0), (3, 1), (4, 2), (5, 23)];
    let ops = build(30, 20, 0, &alias_stores);
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags.iter().filter(|&&t| t == Tag::ArgDot3VecFmsub2).count(),
        1
    );
    assert_parity_masks(ops, 64, Vec::new(), &parity_masks());

    // Negative control: a different base or a second direction not produced by the first
    // fmsub keeps the two ops split.
    let ops = build(33, 20, 23, &stores);
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags.iter().filter(|&&t| t == Tag::ArgDot3VecFmsub).count(),
        2
    );
    assert!(!tags.contains(&Tag::ArgDot3VecFmsub2));
    let ops = build(30, 24, 23, &stores);
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags.iter().filter(|&&t| t == Tag::ArgDot3VecFmsub).count(),
        2
    );
    assert!(!tags.contains(&Tag::ArgDot3VecFmsub2));
}

/// Loop headers and early-exit guards keep their packed tags, so a loop or an `if (c) return`
/// program lowers completely instead of keeping the wide stream for `Slow(ops)`.
#[test]
fn loop_and_exit_control_lowers_into_the_packed_stream() {
    let ops = vec![
        Op::LoopLt {
            a: 0,
            b: 1,
            exit: 3,
        },
        Op::ExitIfCmp {
            op: CmpOp::Lt,
            a: 2,
            b: 3,
            flag: 4,
            skip: 3,
        },
        Op::LoopEnd { target: 0 },
    ];
    let fast = try_lower(&ops).expect("loop control lowers into the packed stream");
    let tags: Vec<u8> = fast.iter().map(|op| op.tag()).collect();
    assert_eq!(tags, vec![Tag::LoopLt, Tag::ExitIfCmp, Tag::LoopEnd]);
    assert!(
        fast.iter().all(|op| op.tag() != Tag::Slow),
        "no op keeps the wide escape hatch"
    );
}

/// Each chained pair fuses and stays bit-identical to the wide stream on full and partial
/// lane masks. The inputs differ per register so a swapped operand changes the result.
#[test]
fn chained_pairs_fuse_and_match_the_wide_stream() {
    let cases: Vec<(Vec<Op>, usize, Vec<u8>)> = vec![
        (
            vec![
                Op::Mul { dst: 3, a: 0, b: 1 },
                Op::MulAdd {
                    dst: 4,
                    a: 2,
                    b: 0,
                    c: 3,
                },
            ],
            5,
            vec![Tag::MulMulAdd],
        ),
        (
            vec![
                Op::MulAdd {
                    dst: 3,
                    a: 0,
                    b: 1,
                    c: 2,
                },
                Op::MulAdd {
                    dst: 4,
                    a: 1,
                    b: 2,
                    c: 3,
                },
            ],
            5,
            vec![Tag::MulAddMulAdd],
        ),
        (
            vec![
                Op::Sub { dst: 3, a: 0, b: 1 },
                Op::Max { dst: 4, a: 3, b: 2 },
            ],
            5,
            vec![Tag::SubMax],
        ),
        (
            vec![
                Op::Sub { dst: 3, a: 0, b: 1 },
                Op::Max { dst: 4, a: 2, b: 3 },
            ],
            5,
            vec![Tag::SubMax],
        ),
        (
            vec![
                Op::Sub { dst: 3, a: 0, b: 1 },
                Op::Min { dst: 4, a: 3, b: 2 },
            ],
            5,
            vec![Tag::SubMin],
        ),
        (
            vec![
                Op::Sub { dst: 3, a: 0, b: 1 },
                Op::Min { dst: 4, a: 2, b: 3 },
            ],
            5,
            vec![Tag::SubMin],
        ),
        (
            vec![
                Op::Mul { dst: 3, a: 0, b: 1 },
                Op::Mul { dst: 4, a: 1, b: 2 },
            ],
            5,
            vec![Tag::Mul2],
        ),
        (
            vec![
                Op::Div { dst: 3, a: 0, b: 1 },
                Op::Lt { dst: 4, a: 0, b: 2 },
            ],
            5,
            vec![Tag::DivLt],
        ),
        (
            vec![
                Op::Max { dst: 3, a: 0, b: 1 },
                Op::Min { dst: 4, a: 1, b: 2 },
            ],
            5,
            vec![Tag::MaxMin],
        ),
    ];
    for (ops, num_regs, want) in cases {
        let (tags, _) = lowered_tags(&ops);
        assert_eq!(tags, want, "{ops:?}");
        assert_parity(ops, num_regs, vec![(2, 1.5)]);
    }
}

/// Two masked moves fuse only when their destinations and the second source stay independent,
/// and `MaskPush` folds its following moves into one op with the push's skip target intact.
#[test]
fn masked_move_pairs_fuse_and_match_the_wide_stream() {
    let movs = vec![
        Op::Gt { dst: 5, a: 0, b: 1 },
        Op::MaskPush { cond: 5, skip: 4 },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskedMov { dst: 4, src: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, imms) = lowered_tags(&movs);
    assert_eq!(
        tags,
        vec![
            Tag::Gt,
            Tag::MaskPushMov2,
            Tag::MaskPop,
            Tag::StoreOutput,
            Tag::StoreOutput
        ]
    );
    assert_eq!(imms[1], 2, "the push skip target follows the fused op");
    assert_parity(movs, 8, vec![(2, 1.0)]);

    let single = vec![
        Op::Gt { dst: 5, a: 0, b: 1 },
        Op::MaskPush { cond: 5, skip: 3 },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&single);
    assert_eq!(
        tags,
        vec![Tag::Gt, Tag::MaskPushMov, Tag::MaskPop, Tag::StoreOutput]
    );
    assert_parity(single, 8, vec![(2, 1.0)]);

    // Negative control: a shared destination keeps the pair split so the second move still
    // reads the first move's store, and a shared source keeps it split for the read order.
    let shared_dst = vec![
        Op::Gt { dst: 5, a: 0, b: 1 },
        Op::MaskPush { cond: 5, skip: 4 },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskedMov { dst: 3, src: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&shared_dst);
    assert_eq!(
        tags,
        vec![
            Tag::Gt,
            Tag::MaskPushMov,
            Tag::MaskedMov,
            Tag::MaskPop,
            Tag::StoreOutput
        ]
    );
    assert_parity(shared_dst, 8, vec![(2, 1.0)]);

    let shared_src = vec![
        Op::Gt { dst: 5, a: 0, b: 1 },
        Op::MaskPush { cond: 5, skip: 4 },
        Op::MaskedMov { dst: 3, src: 0 },
        Op::MaskedMov { dst: 4, src: 3 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 4 },
    ];
    let (tags, _) = lowered_tags(&shared_src);
    assert_eq!(
        tags,
        vec![
            Tag::Gt,
            Tag::MaskPushMov,
            Tag::MaskedMov,
            Tag::MaskPop,
            Tag::StoreOutput
        ]
    );
    assert_parity(shared_src, 8, vec![(2, 1.0)]);
}

/// Negative controls for the chained pairs: a pair whose second op does not read the first
/// result keeps its own dispatches, and a `MulAdd` feeding a unary op keeps the shorter
/// `MulAddUnary` chain instead of taking the preceding `Mul`.
#[test]
fn chained_pairs_keep_unrelated_neighbours_split() {
    let unrelated = vec![
        Op::Mul { dst: 3, a: 0, b: 1 },
        Op::MulAdd {
            dst: 4,
            a: 2,
            b: 0,
            c: 1,
        },
        Op::Sub { dst: 3, a: 0, b: 1 },
        Op::Max { dst: 4, a: 0, b: 2 },
        Op::Mul { dst: 5, a: 0, b: 1 },
        Op::Mul { dst: 3, a: 0, b: 5 },
    ];
    let (tags, _) = lowered_tags(&unrelated);
    assert_eq!(
        tags,
        vec![
            Tag::Mul,
            Tag::MulAdd,
            Tag::Sub,
            Tag::Max,
            Tag::Mul,
            Tag::Mul
        ],
        "no chained pair fuses without the result edge"
    );
    assert_parity(unrelated, 8, vec![(2, 1.5)]);

    let unary_chain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Mul { dst: 3, a: 0, b: 0 },
        Op::MulAdd {
            dst: 4,
            a: 0,
            b: 0,
            c: 3,
        },
        Op::Sin { dst: 5, src: 4 },
        Op::Mul { dst: 6, a: 5, b: 0 },
        Op::Fract { dst: 7, src: 6 },
        Op::StoreOutput { slot: 0, src: 7 },
    ];
    let (tags, _) = lowered_tags(&unary_chain);
    assert!(
        !tags.contains(&Tag::MulMulAdd),
        "the unary chain keeps the `Mul` free instead of one `MulMulAdd` plus a split pair"
    );
    assert!(tags.contains(&Tag::MulAddUnary), "{tags:?}");
    assert_parity(unary_chain, 8, Vec::new());
}

/// The square/dot/exit/vec-square chain collapses into one op and stays bit-exact for full,
/// partial and dead-quad masks; aliasing the flag with a source keeps it split.
#[test]
fn mul_mul_add_exit_vec_bin_fuses_and_matches_the_wide_stream() {
    let ops = vec![
        Op::LoadInput { dst: 2, slot: 0 },
        Op::LoadInput { dst: 3, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::LoadInput { dst: 7, slot: 0 },
        Op::Mul { dst: 4, a: 2, b: 2 },
        Op::MulAdd {
            dst: 5,
            a: 3,
            b: 3,
            c: 4,
        },
        Op::ExitIfCmp {
            op: CmpOp::Gt,
            a: 5,
            b: 6,
            flag: 7,
            skip: 8,
        },
        Op::VecBin {
            op: crate::shader::ir::VecBinOp::Mul,
            count: 2,
            dst: 4,
            a: 2,
            b: 2,
        },
        Op::ReturnVec4 { src: 4 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::MulMulAddExitVecBin2,
            Tag::ReturnVec4,
        ]
    );
    assert_parity_masks(ops, 8, Vec::new(), &parity_masks());

    let aliased_flag = vec![
        Op::LoadInput { dst: 2, slot: 0 },
        Op::LoadInput { dst: 3, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::Mul { dst: 4, a: 2, b: 2 },
        Op::MulAdd {
            dst: 5,
            a: 3,
            b: 3,
            c: 4,
        },
        Op::ExitIfCmp {
            op: CmpOp::Gt,
            a: 5,
            b: 6,
            flag: 3,
            skip: 7,
        },
        Op::VecBin {
            op: crate::shader::ir::VecBinOp::Mul,
            count: 2,
            dst: 4,
            a: 2,
            b: 2,
        },
        Op::ReturnVec4 { src: 4 },
    ];
    let (tags, _) = lowered_tags(&aliased_flag);
    assert!(!tags.contains(&Tag::MulMulAddExitVecBin2), "{tags:?}");

    let aliased_threshold = vec![
        Op::LoadInput { dst: 2, slot: 0 },
        Op::LoadInput { dst: 3, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::Mul { dst: 4, a: 2, b: 2 },
        Op::MulAdd {
            dst: 5,
            a: 3,
            b: 3,
            c: 4,
        },
        Op::ExitIfCmp {
            op: CmpOp::Gt,
            a: 5,
            b: 5,
            flag: 7,
            skip: 8,
        },
        Op::VecBin {
            op: crate::shader::ir::VecBinOp::Mul,
            count: 2,
            dst: 4,
            a: 2,
            b: 2,
        },
        Op::ReturnVec4 { src: 4 },
    ];
    let (tags, _) = lowered_tags(&aliased_threshold);
    assert!(!tags.contains(&Tag::MulMulAddExitVecBin2), "{tags:?}");

    let aliased_dot_flag = vec![
        Op::LoadInput { dst: 2, slot: 0 },
        Op::LoadInput { dst: 3, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::Mul { dst: 4, a: 2, b: 2 },
        Op::MulAdd {
            dst: 5,
            a: 3,
            b: 3,
            c: 4,
        },
        Op::ExitIfCmp {
            op: CmpOp::Gt,
            a: 5,
            b: 6,
            flag: 5,
            skip: 8,
        },
        Op::VecBin {
            op: crate::shader::ir::VecBinOp::Mul,
            count: 2,
            dst: 4,
            a: 2,
            b: 2,
        },
        Op::ReturnVec4 { src: 4 },
    ];
    let (tags, _) = lowered_tags(&aliased_dot_flag);
    assert!(!tags.contains(&Tag::MulMulAddExitVecBin2), "{tags:?}");
    assert_parity_masks(aliased_threshold, 8, Vec::new(), &parity_masks());
}

#[test]
fn sin_fast_lane4_matches_the_simd_polynomial_bits() {
    const FRAC_1_PI: f32 = core::f32::consts::FRAC_1_PI;
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    fn reference(x: f32) -> f32 {
        let k = (x * FRAC_1_PI).round_ties_even() + 0.0;
        let mut r = x - k * PI_1;
        r -= k * PI_2;
        r -= k * PI_3;
        let r2 = r * r;
        let r4 = r2 * r2;
        let p = r4.mul_add(C7.mul_add(r2, C5), C3.mul_add(r2, C1));
        let y = r * p;
        let bits = y.to_bits() ^ (((k as i32) as u32) << 31);
        f32::from_bits(bits)
    }
    let edges = [
        0.0f32,
        -0.0,
        1.0,
        -1.0,
        2.0,
        -2.0,
        core::f32::consts::PI,
        -core::f32::consts::PI,
        0.5,
        -0.5,
        65_536.0,
        -65_536.0,
        65_535.0,
        -65_535.0,
        1e-6,
        -1e-6,
    ];
    let mut seed = 0x1234_5678u32;
    let mut xs = [0.0f32; 16];
    for round in 0..2048 {
        for lane in 0..16 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let unit = (seed >> 8) as f32 / 16_777_216.0;
            xs[lane] = if round == 0 {
                edges[lane]
            } else {
                (unit * 2.0 - 1.0) * 65_536.0
            };
        }
        let quads = core::array::from_fn::<_, 4, _>(|q| {
            let base = q * 4;
            super::sin_fast_lane4(Lane4::from_f32s(
                xs[base],
                xs[base + 1],
                xs[base + 2],
                xs[base + 3],
            ))
            .to_f32s()
        });
        let got = core::array::from_fn::<f32, 16, _>(|i| quads[i / 4][i % 4]);
        let want = core::array::from_fn(|i| reference(xs[i]));
        assert_eq!(
            got.map(f32::to_bits),
            want.map(f32::to_bits),
            "round {round}"
        );
    }
}

/// `SubMulAdd` reuses values it already loaded when the `MulAdd` operands alias the `Sub`
/// sources or destination, and stays bit-identical to the wide stream.
#[test]
fn sub_mul_add_aliases_match_the_wide_stream() {
    let cases: [(u16, u16, u16, u16, u16, u16, u16); 6] = [
        (1, 2, 3, 4, 0, 2, 1),
        (1, 2, 3, 4, 3, 1, 2),
        (1, 2, 3, 4, 1, 0, 2),
        (1, 2, 3, 4, 2, 3, 0),
        (1, 2, 1, 4, 1, 0, 2),
        (1, 2, 2, 4, 2, 2, 1),
    ];
    for (sub_a, sub_b, sub_dst, dst, a, b, c) in cases {
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::Sub {
                dst: sub_dst,
                a: sub_a,
                b: sub_b,
            },
            Op::MulAdd { dst, a, b, c },
        ];
        for r in 0..5u16 {
            ops.push(Op::StoreOutput { slot: r, src: r });
        }
        let (tags, _) = lowered_tags(&ops);
        assert!(
            matches!(tags[3], Tag::SubMulAdd | Tag::SubMulAddFast),
            "{tags:?}"
        );
        assert_parity(ops, 8, Vec::new());
    }
}

/// `VecBinS` multiply then subtract fuses only when the lane windows stay independent and
/// the second scalar is not overwritten by the first store; both forms match the wide stream.
#[test]
fn vec_bin_s_mul_sub_fusion_matches_the_wide_stream() {
    use crate::shader::ir::VecBinOp;
    for op in [VecBinOp::Sub, VecBinOp::SubR] {
        let ops = vec![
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
                op,
                count: 2,
                dst: 5,
                a: 3,
                s: 2,
            },
            Op::StoreOutput { slot: 0, src: 5 },
            Op::StoreOutput { slot: 1, src: 6 },
        ];
        let (tags, _) = lowered_tags(&ops);
        assert_eq!(
            tags,
            vec![
                Tag::LoadInput,
                Tag::LoadInput,
                Tag::LoadInput,
                Tag::VecBinSMulSub,
                Tag::StoreOutput,
                Tag::StoreOutput,
            ]
        );
        assert_parity_masks(ops, 8, Vec::new(), &parity_masks());
    }

    let scalar_in_dst = vec![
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
            op: VecBinOp::Sub,
            count: 2,
            dst: 5,
            a: 3,
            s: 4,
        },
        Op::StoreOutput { slot: 0, src: 5 },
        Op::StoreOutput { slot: 1, src: 6 },
    ];
    let (tags, _) = lowered_tags(&scalar_in_dst);
    assert!(!tags.contains(&Tag::VecBinSMulSub), "{tags:?}");
    assert_parity_masks(scalar_in_dst, 8, Vec::new(), &parity_masks());

    let in_place = vec![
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
            op: VecBinOp::SubR,
            count: 2,
            dst: 3,
            a: 3,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&in_place);
    assert_eq!(tags[3], Tag::VecBinSMulSub, "{tags:?}");
    assert_parity_masks(in_place, 8, Vec::new(), &parity_masks());
}

/// Two chained `VecBinS` multiplies fuse only when the lane windows stay independent and the
/// second scalar is not overwritten by the first store.
#[test]
fn vec_bin_s_mul_mul_fusion_matches_the_wide_stream() {
    use crate::shader::ir::VecBinOp;
    let ops = vec![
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
            op: VecBinOp::Mul,
            count: 2,
            dst: 5,
            a: 3,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 5 },
        Op::StoreOutput { slot: 1, src: 6 },
    ];
    let (tags, _) = lowered_tags(&ops);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::VecBinSMulMul,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity_masks(ops, 8, Vec::new(), &parity_masks());

    let in_place = vec![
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
            op: VecBinOp::Mul,
            count: 2,
            dst: 3,
            a: 3,
            s: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&in_place);
    assert_eq!(tags[3], Tag::VecBinSMulMul, "{tags:?}");
    assert_parity_masks(in_place, 8, Vec::new(), &parity_masks());

    let scalar_in_dst = vec![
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
            op: VecBinOp::Mul,
            count: 2,
            dst: 5,
            a: 3,
            s: 4,
        },
        Op::StoreOutput { slot: 0, src: 5 },
        Op::StoreOutput { slot: 1, src: 6 },
    ];
    let (tags, _) = lowered_tags(&scalar_in_dst);
    assert!(!tags.contains(&Tag::VecBinSMulMul), "{tags:?}");
    assert_parity_masks(scalar_in_dst, 8, Vec::new(), &parity_masks());
}

/// The `Sub`/`Div`/`Clamp` chain and the accumulator `MaskedAdd`/`MaskPop`/`MaskedAdd`/loop
/// tail fuse and stay bit-identical to the wide stream for full and partial lane masks.
#[test]
fn sub_div_clamp_and_masked_add_loop_fusions_match_the_wide_stream() {
    let chain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadConst { dst: 3, idx: 0 },
        Op::LoadConst { dst: 4, idx: 1 },
        Op::Sub { dst: 5, a: 3, b: 0 },
        Op::Div { dst: 6, a: 5, b: 1 },
        Op::Clamp {
            dst: 5,
            x: 6,
            lo: 4,
            hi: 3,
        },
        Op::StoreOutput { slot: 0, src: 5 },
    ];
    let (tags, _) = lowered_tags(&chain);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::LoadConst,
            Tag::LoadConst,
            Tag::SubDivClamp,
            Tag::StoreOutput,
        ]
    );
    assert_parity_masks(chain, 8, vec![(3, 1.0), (4, 0.0)], &parity_masks());

    let aliased_chain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::Sub { dst: 3, a: 0, b: 1 },
        Op::Div { dst: 4, a: 3, b: 3 },
        Op::Clamp {
            dst: 3,
            x: 4,
            lo: 1,
            hi: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (tags, _) = lowered_tags(&aliased_chain);
    assert!(!tags.contains(&Tag::SubDivClamp), "{tags:?}");
    assert_parity_masks(aliased_chain, 8, Vec::new(), &parity_masks());

    let loop_tail = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::MaskedAdd { dst: 2, a: 2, b: 0 },
        Op::MaskPop,
        Op::MaskedAdd { dst: 3, a: 3, b: 0 },
        Op::LoopEnd { target: 6 },
        Op::StoreOutput { slot: 0, src: 2 },
        Op::StoreOutput { slot: 1, src: 3 },
    ];
    let (tags, _) = lowered_tags(&loop_tail);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::MaskedAddMaskPopMaskedAddLoopEnd,
            Tag::StoreOutput,
            Tag::StoreOutput,
        ]
    );
    assert_parity_masks(loop_tail, 8, vec![(2, 1.0), (3, 2.0)], &parity_masks());
}

/// The alias-free `Sub`/`MulAdd` and `Add`/`Mul` shapes take their compact handlers while
/// every aliased or unrelated shape stays bit-identical to the wide stream.
#[test]
fn sub_mul_add_and_add_mul_fast_paths_match_the_wide_stream() {
    let fast_sub = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::Sub { dst: 3, a: 1, b: 2 },
        Op::MulAdd {
            dst: 4,
            a: 3,
            b: 1,
            c: 2,
        },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&fast_sub);
    assert_eq!(tags[3], Tag::SubMulAddFast, "{tags:?}");
    assert_parity(fast_sub, 8, Vec::new());

    let fast_add = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::Add { dst: 3, a: 0, b: 1 },
        Op::Mul { dst: 4, a: 3, b: 2 },
        Op::StoreOutput { slot: 0, src: 3 },
        Op::StoreOutput { slot: 1, src: 4 },
    ];
    let (tags, _) = lowered_tags(&fast_add);
    assert_eq!(tags[3], Tag::AddMul, "{tags:?}");
    assert_parity(fast_add, 8, Vec::new());

    let aliased_add = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Add { dst: 2, a: 0, b: 1 },
        Op::Mul { dst: 2, a: 2, b: 2 },
        Op::StoreOutput { slot: 0, src: 2 },
    ];
    let (tags, _) = lowered_tags(&aliased_add);
    assert_eq!(tags[2], Tag::AddMul, "{tags:?}");
    assert_parity(aliased_add, 8, Vec::new());

    let aliased_sub = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Sub { dst: 2, a: 0, b: 1 },
        Op::MulAdd {
            dst: 2,
            a: 2,
            b: 0,
            c: 1,
        },
        Op::StoreOutput { slot: 0, src: 2 },
    ];
    let (tags, _) = lowered_tags(&aliased_sub);
    assert_eq!(tags[2], Tag::SubMulAddFast, "{tags:?}");
    assert_parity(aliased_sub, 8, Vec::new());
}

#[test]
fn discard_guard_fuses_only_outside_loops() {
    let simple = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip: 4 },
        Op::Discard,
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let (tags, _) = lowered_tags(&simple);
    assert_eq!(
        tags,
        vec![Tag::LoadInput, Tag::Lt, Tag::MaskDiscard, Tag::StoreOutput]
    );

    let compare = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 0,
            b: 1,
            skip: 4,
        },
        Op::Discard,
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let (tags, _) = lowered_tags(&compare);
    assert_eq!(
        tags,
        vec![
            Tag::LoadInput,
            Tag::LoadInput,
            Tag::MaskDiscard,
            Tag::StoreOutput
        ]
    );

    let looped = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::LoopLt {
            a: 3,
            b: 4,
            exit: 7,
        },
        Op::MaskPush { cond: 1, skip: 5 },
        Op::Discard,
        Op::MaskPop,
        Op::LoopEnd { target: 2 },
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    let (tags, _) = lowered_tags(&looped);
    assert!(tags.contains(&Tag::MaskPush), "{tags:?}");
    assert!(!tags.contains(&Tag::MaskDiscard), "{tags:?}");
}

mod parity;
