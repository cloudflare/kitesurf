// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer unit tests, second group: vectorization, fmsub, reductions, and powers.

use super::*;

#[test]
pub(super) fn vector_select_loop_conversion_matches_the_unoptimized_shader() {
    // for (i = 0; i < fx; i++) { v = vec3(fx); if (v.x > 8.0) v = c; acc += v.x; }
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 14, src: 0 },
        Op::LoopLt {
            a: 10,
            b: 14,
            exit: 20,
        },
        Op::Mov { dst: 11, src: 0 },
        Op::Mov { dst: 12, src: 0 },
        Op::Mov { dst: 13, src: 0 },
        Op::Lt {
            dst: 15,
            a: 11,
            b: 6,
        },
        Op::MaskPush { cond: 15, skip: 14 },
        Op::VecMaskedMov {
            count: 3,
            dst: 11,
            src: 8,
        },
        Op::MaskPop,
        Op::MaskedAdd {
            dst: 9,
            a: 9,
            b: 11,
        },
        Op::MaskedAdd {
            dst: 9,
            a: 9,
            b: 12,
        },
        Op::MaskedAdd {
            dst: 9,
            a: 9,
            b: 13,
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
        vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.0), (10, 0.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "the loop-local vector if should convert: {:?}",
        optimized.ops
    );
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMaskedMov { .. })),
        "the vector masked move should be gone: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn if_convert_unlocks_a_raymarch_loop_and_fuses_fmsub() {
    // p = fx; tmp = 2*p; best = v0; s = p.y;
    // if (s1 > s) { s = s1; best = v1; } if (s2 > s) { s = s2; best = v2; }
    // p = tmp - best; acc += dot(p, p); i++;
    let mut body = vec![
        Op::Mov { dst: 9, src: 7 },
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 11, src: 0 },
        Op::Mov { dst: 23, src: 4 },
        Op::Mov { dst: 24, src: 1 },
        Op::Mov { dst: 25, src: 2 },
        Op::Mov { dst: 27, src: 3 },
        Op::Mov { dst: 28, src: 4 },
        Op::Mov { dst: 29, src: 1 },
        Op::LoopLt {
            a: 10,
            b: 11,
            exit: 36,
        },
        Op::Mov { dst: 12, src: 0 },
        Op::Mov { dst: 13, src: 0 },
        Op::Mov { dst: 14, src: 7 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 15,
            a: 12,
            s: 30,
        },
        Op::Mov { dst: 18, src: 1 },
        Op::Mov { dst: 19, src: 2 },
        Op::Mov { dst: 20, src: 3 },
        Op::Mov { dst: 21, src: 13 },
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 6,
            b: 21,
            skip: 26,
        },
        Op::MaskedMov { dst: 21, src: 6 },
        Op::VecMaskedMov {
            count: 3,
            dst: 18,
            src: 23,
        },
        Op::MaskPop,
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 8,
            b: 21,
            skip: 30,
        },
        Op::MaskedMov { dst: 21, src: 8 },
        Op::VecMaskedMov {
            count: 3,
            dst: 18,
            src: 27,
        },
        Op::MaskPop,
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 12,
            a: 15,
            b: 18,
        },
        Op::Dot3 {
            dst: 34,
            a: 12,
            b: 12,
        },
        Op::MaskedAdd {
            dst: 9,
            a: 9,
            b: 34,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 14 },
        Op::Mov { dst: 40, src: 9 },
        Op::Mov { dst: 41, src: 7 },
        Op::Mov { dst: 42, src: 7 },
        Op::Mov { dst: 43, src: 7 },
    ];
    body.extend(stores(40));
    let raw = frag(
        with_prologue(body),
        44,
        vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 9.0), (30, 2.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. } | Op::MaskPop)),
        "every if should convert: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "expected a vec3 Select: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecFmsubS { count: 3, .. })),
        "expected a vec3 fmsub: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn keeps_an_ifcmp_masked_when_its_destination_escapes() {
    // The same loop, but `best` is read after the loop: converting would corrupt exited lanes.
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
        Op::Mov { dst: 20, src: 11 },
        Op::Mov { dst: 21, src: 9 },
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
            .any(|op| matches!(op, Op::IfCmp { .. })),
        "an escaping destination must keep the mask: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn folds_constant_axis_dot3() {
    let mut body = vec![
        Op::Dot3 {
            dst: 10,
            a: 1,
            b: 30,
        },
        Op::Dot3 {
            dst: 11,
            a: 1,
            b: 33,
        },
        Op::Dot3 {
            dst: 12,
            a: 1,
            b: 36,
        },
        Op::Dot3 {
            dst: 13,
            a: 1,
            b: 39,
        },
    ];
    body.extend(stores(10));
    let consts = vec![
        (30, 0.0),
        (31, 1.0),
        (32, 0.0),
        (33, 1.0),
        (34, 0.0),
        (35, 0.0),
        (36, -1.0),
        (37, 0.0),
        (38, 0.0),
        (39, 2.0),
        (40, 0.0),
        (41, 0.0),
    ];
    let raw = frag(with_prologue(body), 50, consts, Vec::new());
    // Keep every lane positive so the `-1.0` lane does not distinguish `-0.0` from `+0.0`.
    let inputs: Vec<Lane16> = (0..4)
        .map(|s| lanes(|i| i as f32 * 0.5 + 1.0 + s as f32))
        .collect();
    let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .all(|op| !matches!(op, Op::Dot3 { .. })),
        "every axis-aligned dot should fold: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn keeps_a_dot3_with_two_nonzero_constants() {
    let mut body = vec![Op::Dot3 {
        dst: 10,
        a: 1,
        b: 30,
    }];
    body.extend(stores(10));
    let consts = vec![
        (11, 0.5),
        (12, 0.25),
        (13, 1.0),
        (30, 1.0),
        (31, 2.0),
        (32, 0.0),
    ];
    let raw = frag(with_prologue(body), 40, consts, Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
        "a dot with two non-zero lanes must stay: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn coalesces_vector_fmadd_runs() {
    let mut body = vec![
        Op::MulAdd {
            dst: 20,
            a: 1,
            b: 5,
            c: 9,
        },
        Op::MulAdd {
            dst: 21,
            a: 2,
            b: 6,
            c: 10,
        },
        Op::MulAdd {
            dst: 22,
            a: 3,
            b: 7,
            c: 11,
        },
        Op::MulAdd {
            dst: 23,
            a: 4,
            b: 8,
            c: 12,
        },
    ];
    body.extend(stores(20));
    let consts = vec![
        (5, 1.5),
        (6, 2.0),
        (7, 3.0),
        (8, 4.0),
        (9, 0.5),
        (10, 0.25),
        (11, 0.125),
        (12, 0.0625),
    ];
    let raw = frag(with_prologue(body), 24, consts, Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecFmadd { count: 4, .. })),
        "expected a vec4 FMA: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn fuses_vector_multiply_subtract_into_fmsub() {
    let mut body = vec![
        Op::Mul {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::Mul {
            dst: 11,
            a: 2,
            b: 5,
        },
        Op::Mul {
            dst: 12,
            a: 3,
            b: 5,
        },
        Op::Mul {
            dst: 13,
            a: 4,
            b: 5,
        },
        Op::Sub {
            dst: 20,
            a: 10,
            b: 6,
        },
        Op::Sub {
            dst: 21,
            a: 11,
            b: 7,
        },
        Op::Sub {
            dst: 22,
            a: 12,
            b: 8,
        },
        Op::Sub {
            dst: 23,
            a: 13,
            b: 9,
        },
    ];
    body.extend(stores(20));
    let consts = vec![(5, 2.0), (6, 0.5), (7, 0.25), (8, 0.125), (9, 0.0625)];
    let raw = frag(with_prologue(body), 24, consts, Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecFmsubS { count: 4, .. })),
        "expected a vec4 fmsub: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn folds_mul_add_constant_identities() {
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::MulAdd {
                dst: 20,
                a: 1,
                b: 5,
                c: 6,
            },
            Op::MulAdd {
                dst: 21,
                a: 1,
                b: 2,
                c: 7,
            },
            Op::MulAdd {
                dst: 22,
                a: 8,
                b: 2,
                c: 3,
            },
            Op::Mul {
                dst: 23,
                a: 1,
                b: 9,
            },
            Op::MulAdd {
                dst: 24,
                a: 5,
                b: 8,
                c: 6,
            },
            Op::MulAdd {
                dst: 25,
                a: 1,
                b: 6,
                c: 2,
            },
        ],
        num_regs: 30,
        const_inits: vec![(5, 0.0), (6, 3.0), (7, 0.0), (8, 1.0), (9, -1.0)],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::fold_constants(&mut shader, &mut super::Scratch::default());
    assert!(
        matches!(shader.ops[0], Op::Mov { dst: 20, src: 6 }),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(
            shader.ops[1],
            Op::Mul {
                dst: 21,
                a: 1,
                b: 2
            }
        ),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(
            shader.ops[2],
            Op::Add {
                dst: 22,
                a: 2,
                b: 3
            }
        ),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(shader.ops[3], Op::Neg { dst: 23, src: 1 }),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(shader.ops[4], Op::Mov { dst: 24, src: 6 }),
        "{:?}",
        shader.ops
    );
    // A non-identity factor and non-zero addend must stay a fused multiply-add.
    assert!(
        matches!(shader.ops[5], Op::MulAdd { dst: 25, .. }),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn fuses_non_adjacent_multiply_subtract_in_one_block() {
    let ops = vec![
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 1,
            s: 5,
        },
        Op::Mov { dst: 20, src: 6 },
        Op::Add {
            dst: 21,
            a: 7,
            b: 8,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 11,
            a: 10,
            b: 3,
        },
    ];
    let out = fmsub_ops(ops.clone(), 32, vec![]);
    assert_eq!(out.len(), 3, "{out:?}");
    assert!(
        matches!(
            out[2],
            Op::VecFmsubS {
                count: 3,
                dst: 11,
                a: 1,
                s: 5,
                c: 3
            }
        ),
        "{out:?}"
    );

    // Writing the multiply's `a` between the pair keeps both ops.
    let mut blocked = ops.clone();
    blocked[2] = Op::Mov { dst: 1, src: 6 };
    let out = fmsub_ops(blocked, 32, vec![]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );

    // Reading the product between the pair keeps both ops too.
    let mut blocked = ops.clone();
    blocked[1] = Op::Mov { dst: 6, src: 10 };
    let out = fmsub_ops(blocked, 32, vec![]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );

    // Reading the product after the subtract keeps both ops: the product is still live.
    let mut live = ops.clone();
    live.push(Op::Add {
        dst: 12,
        a: 10,
        b: 9,
    });
    let out = fmsub_ops(live, 32, vec![]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn fuses_reversed_multiply_subtract_through_a_negated_constant() {
    // `x - a * s` is `a * -s + x`; `VecFmsubS` only computes `a * s - c`.
    let ops = vec![
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 1,
            s: 5,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 11,
            a: 3,
            b: 10,
        },
    ];
    let out = fmsub_ops(ops.clone(), 32, vec![(5, 289.0)]);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(
        matches!(out[0], Op::VecFmaddS { count: 3, dst: 11, a: 1, s, c: 3 } if s == 32),
        "{out:?}"
    );

    // A scalar that is neither a constant nor a uniform has no negated form to reuse.
    let out = fmsub_ops(ops, 32, vec![]);
    assert_eq!(out.len(), 2, "{out:?}");
}

#[test]
pub(super) fn reversed_fmsub_keeps_the_pair_when_the_product_stays_live() {
    let mul = Op::VecBinS {
        op: VecBinOp::Mul,
        count: 3,
        dst: 10,
        a: 1,
        s: 5,
    };
    let sub = Op::VecBin {
        op: VecBinOp::Sub,
        count: 3,
        dst: 11,
        a: 3,
        b: 10,
    };
    // A second reader of the product keeps the multiply.
    let out = fmsub_ops(
        vec![
            mul,
            sub,
            Op::Add {
                dst: 12,
                a: 10,
                b: 4,
            },
        ],
        32,
        vec![(5, 289.0)],
    );
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
    // A write to the multiply's vector factor between the pair keeps both ops too.
    let out = fmsub_ops(
        vec![mul, Op::Mov { dst: 1, src: 6 }, sub],
        32,
        vec![(5, 289.0)],
    );
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
    // An aliased destination would read lanes the fused op already wrote.
    let aliased = Op::VecBin {
        op: VecBinOp::Sub,
        count: 3,
        dst: 2,
        a: 3,
        b: 10,
    };
    let out = fmsub_ops(vec![mul, aliased], 32, vec![(5, 289.0)]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
    // A reader in a later block keeps the multiply: the loop's back edge means the block
    // scan cannot prove the product dead.
    let looped = vec![
        Op::LoopPush { cond: 7, exit: 6 },
        mul,
        sub,
        Op::LoopEnd { target: 0 },
        Op::Add {
            dst: 30,
            a: 10,
            b: 4,
        },
    ];
    let out = fmsub_ops(looped, 32, vec![(5, 289.0)]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn mod289_reverse_fmsub_matches_the_unoptimized_shader() {
    // The `mod289` idiom is the reversed form: `x - floor(x * (1/289)) * 289`.
    let fs = r#"
            precision highp float;
            varying vec3 v_p;
            void main() {
                vec3 x = v_p * 1.7 + 0.3;
                vec3 y = x - floor(x * (1.0 / 289.0)) * 289.0;
                gl_FragColor = vec4(y, 1.0);
            }
        "#;
    let (raw, _) = compile_frag(fs);
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecFmaddS { count: 3, .. })),
        "expected the reversed fusion: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn coalesce_copy_chains_moves_the_producer_onto_the_copy() {
    // A three-lane copy out of a three-lane temporary; the copy is not the group's first
    // touch, so the allocator's own coalescing cannot merge it.
    let ops = vec![
        Op::LoadInput { dst: 1, slot: 0 },
        Op::LoadInput { dst: 2, slot: 1 },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 3,
            dst: 3,
            a: 1,
            b: 2,
        },
        Op::VecMov {
            count: 3,
            dst: 10,
            src: 3,
        },
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 1, src: 11 },
        Op::StoreOutput { slot: 2, src: 12 },
    ];
    let mut shader = compiled_shader(ops.clone(), 13, vec![]);
    assert!(super::coalesce_copy_chains(&mut shader), "{:?}", shader.ops);
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{:?}",
        shader.ops
    );
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecBin { dst: 10, .. })),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn reversed_fmsub_negates_a_uniform_scalar_once_in_setup() {
    let ops = vec![
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 1,
            s: 5,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 11,
            a: 3,
            b: 10,
        },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 20,
            a: 1,
            s: 5,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 21,
            a: 3,
            b: 20,
        },
    ];
    let mut shader = compiled_shader(ops, 32, vec![]);
    shader.uniform_inits.push((5, 0));
    super::fuse_vec_fmsub(&mut shader);
    assert!(
        matches!(shader.ops[..], [Op::VecFmaddS { .. }, Op::VecFmaddS { .. }]),
        "{:?}",
        shader.ops
    );
    // One `Neg` in setup feeds both sites.
    assert!(
        matches!(shader.setup_ops[..], [Op::Neg { src: 5, .. }]),
        "{:?}",
        shader.setup_ops
    );
    assert_eq!(shader.num_regs, 33);
}

#[test]
pub(super) fn coalesced_copy_chain_matches_the_unoptimized_shader() {
    // A three-lane copy of a temporary into registers the same lanes already read.
    let mut body = vec![
        Op::Mul {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::Mul {
            dst: 11,
            a: 2,
            b: 5,
        },
        Op::Mul {
            dst: 12,
            a: 3,
            b: 5,
        },
        Op::Mov { dst: 20, src: 10 },
        Op::Mov { dst: 21, src: 11 },
        Op::Mov { dst: 22, src: 12 },
        Op::Add {
            dst: 30,
            a: 20,
            b: 6,
        },
        Op::Add {
            dst: 31,
            a: 21,
            b: 6,
        },
        Op::Add {
            dst: 32,
            a: 22,
            b: 6,
        },
    ];
    body.extend([
        Op::StoreOutput { slot: 0, src: 30 },
        Op::StoreOutput { slot: 1, src: 31 },
        Op::StoreOutput { slot: 2, src: 32 },
        Op::StoreOutput { slot: 3, src: 7 },
    ]);
    let raw = frag(
        with_prologue(body),
        40,
        vec![(5, 1.5), (6, 0.25), (7, 1.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { .. })),
        "the copy should be coalesced away: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn coalesce_copy_chains_refuses_live_sources_and_clobbered_destinations() {
    let body = |extra: Vec<Op>| {
        let mut ops = vec![
            Op::LoadInput { dst: 1, slot: 0 },
            Op::LoadInput { dst: 2, slot: 1 },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                dst: 3,
                a: 1,
                b: 2,
            },
        ];
        ops.extend(extra);
        ops.push(Op::VecMov {
            count: 3,
            dst: 10,
            src: 3,
        });
        ops.extend([
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
        ]);
        ops
    };
    // A second reader of the source keeps the copy.
    let ops = body(vec![Op::Add {
        dst: 20,
        a: 3,
        b: 2,
    }]);
    let mut shader = compiled_shader(ops, 21, vec![]);
    assert!(
        !super::coalesce_copy_chains(&mut shader),
        "{:?}",
        shader.ops
    );
    // A read of the destination before the copy keeps it: that read sees the old value.
    let ops = body(vec![Op::Add {
        dst: 20,
        a: 10,
        b: 2,
    }]);
    let mut shader = compiled_shader(ops, 21, vec![]);
    assert!(
        !super::coalesce_copy_chains(&mut shader),
        "{:?}",
        shader.ops
    );
    // A write to the destination before the copy keeps it.
    let ops = body(vec![Op::Mov { dst: 11, src: 2 }]);
    let mut shader = compiled_shader(ops, 21, vec![]);
    assert!(
        !super::coalesce_copy_chains(&mut shader),
        "{:?}",
        shader.ops
    );
    // A pinned constant source is never renamed.
    let ops = body(vec![]);
    let mut shader = compiled_shader(ops, 21, vec![(3, 0.5)]);
    assert!(
        !super::coalesce_copy_chains(&mut shader),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn if_convert_fires_after_vectorization_on_compiled_glsl() {
    // A raymarch loop whose per-iteration `best` is loop-local, so exited lanes never read it.
    let vs = "#version 300 es\nin vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = r#"#version 300 es
            precision mediump float;
            uniform vec3 v0;
            uniform vec3 v1;
            uniform vec3 v2;
            uniform float u_n;
            out vec4 fragColor;
            void main() {
                vec3 p = vec3(gl_FragCoord.x * 0.1, gl_FragCoord.y * 0.1, 0.0);
                for (float i = 0.0; i < u_n; i += 1.0) {
                    vec3 best = v0;
                    float s = p.y;
                    vec3 tmp = p * 2.0;
                    if (v1.x > s) { s = v1.x; best = v1; }
                    if (v2.x > s) { s = v2.x; best = v2; }
                    p = tmp - best;
                }
                fragColor = vec4(p, 1.0);
            }
        "#;
    let program = crate::shader::compile_and_link(vs, fs, crate::shader::ir::GlApi::WebGl2, &[])
        .expect("compiles");
    assert!(
        !program
            .fs
            .ops
            .iter()
            .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. } | Op::MaskPop)),
        "the loop ifs should convert: {:?}",
        program.fs.ops
    );
    assert!(
        program
            .fs
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "conversion must run after vectorization: {:?}",
        program.fs.ops
    );
}

#[test]
pub(super) fn fmsub_fusion_refuses_aliasing_and_shared_intermediates() {
    let mul = Op::VecBinS {
        op: VecBinOp::Mul,
        count: 4,
        dst: 10,
        a: 1,
        s: 5,
    };
    let sub = Op::VecBin {
        op: VecBinOp::Sub,
        count: 4,
        dst: 20,
        a: 10,
        b: 6,
    };
    assert!(super::try_fuse_fmsub(mul, sub).is_some());

    // A partially overlapping `c` range would read a lane the fused op already wrote.
    let overlapping = Op::VecBin {
        op: VecBinOp::Sub,
        count: 4,
        dst: 20,
        a: 10,
        b: 19,
    };
    assert!(super::try_fuse_fmsub(mul, overlapping).is_none());

    // `c == tmp` reads the value the fused op no longer computes.
    let same = Op::VecBin {
        op: VecBinOp::Sub,
        count: 4,
        dst: 20,
        a: 10,
        b: 10,
    };
    assert!(super::try_fuse_fmsub(mul, same).is_none());

    // A shared intermediate must stay live for its other readers, even a non-base lane.
    let ops = vec![
        mul,
        Op::Add {
            dst: 11,
            a: 1,
            b: 2,
        },
        Op::Mov { dst: 30, src: 11 },
        sub,
    ];
    let out = fmsub_ops(ops, 32, vec![]);
    assert!(
        out.iter().any(|op| matches!(op, Op::VecBinS { .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn loop_carried_accepts_block_local_temps_under_a_break_gate() {
    // for (i = 0; i < 4 && keep; i++) { q = vec3(fx, 0, 0); s = 0;
    //   if (q.x < 8) { q = c; s = 2; }       // depth 2, converts to selects
    //   if (q.x > 4) keep = false;           // depth 2 break gate
    //   if (keep) { tmp = q * 2; acc += max(q.x * 2, s) + tmp.y; } }
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 11, src: 7 },
        Op::Not { dst: 15, src: 7 },
        Op::LoopLtAnd {
            a: 10,
            b: 9,
            flag: 15,
            exit: 29,
        },
        Op::Mov { dst: 50, src: 0 },
        Op::Mov { dst: 51, src: 7 },
        Op::Mov { dst: 52, src: 7 },
        Op::Mov { dst: 16, src: 7 },
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 50,
            b: 6,
            skip: 16,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 50,
            src: 20,
        },
        Op::MaskedMov { dst: 16, src: 8 },
        Op::MaskPop,
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 50,
            b: 9,
            skip: 19,
        },
        Op::MaskedMov { dst: 15, src: 7 },
        Op::EndIfExit { flag: 15, skip: 26 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 30,
            a: 50,
            s: 8,
        },
        Op::Mul {
            dst: 35,
            a: 50,
            b: 8,
        },
        Op::Max {
            dst: 36,
            a: 35,
            b: 16,
        },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 36,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 30,
            a: 30,
            b: 25,
        },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 31,
        },
        Op::MaskPop,
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 8 },
        Op::Mov { dst: 40, src: 11 },
        Op::Mov { dst: 41, src: 11 },
        Op::Mov { dst: 42, src: 11 },
        Op::Mov { dst: 43, src: 11 },
    ];
    body.extend(stores(40));
    let consts = vec![
        (5, 1.0),
        (6, 8.0),
        (7, 0.0),
        (8, 2.0),
        (9, 4.0),
        (20, 0.5),
        (21, 0.25),
        (22, 0.125),
        (25, 1.5),
        (26, 1.25),
        (27, 1.125),
    ];
    let raw = frag(with_prologue(body), 56, consts, Vec::new());
    let converted = convert(&raw.ops);
    assert!(
        !converted
            .iter()
            .any(|op| matches!(op, Op::IfCmp { a: 50, b: 6, .. })),
        "the block-local depth-2 temporaries must not block conversion: {converted:?}"
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskPush { .. })),
        "the convertible if must become selects: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .filter(|op| matches!(op, Op::IfCmp { .. }))
            .count()
            == 1,
        "only the break gate stays a mask: {:?}",
        optimized.ops
    );
    // The break gate keeps one mask level, so its pop is the one that must survive.
    assert!(
        optimized
            .ops
            .iter()
            .filter(|op| matches!(op, Op::MaskPop))
            .count()
            == 1,
        "only the break gate's level is popped: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "expected a vec3 select: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecFmsubS { count: 3, .. })),
        "expected a vec3 fmsub: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn if_convert_refuses_a_depth_two_temp_read_after_the_mask_pop() {
    // The same loop, but `t1 = q.x * 2` is read after `MaskPop` at depth 1, so an exited lane
    // could observe a value the converted if produced for a different mask.
    let mut body = vec![
        Op::Mov { dst: 10, src: 7 },
        Op::Mov { dst: 11, src: 7 },
        Op::Not { dst: 15, src: 7 },
        Op::LoopLtAnd {
            a: 10,
            b: 9,
            flag: 15,
            exit: 26,
        },
        Op::Mov { dst: 50, src: 0 },
        Op::Mov { dst: 51, src: 7 },
        Op::Mov { dst: 52, src: 7 },
        Op::Mov { dst: 16, src: 7 },
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 50,
            b: 6,
            skip: 16,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 50,
            src: 20,
        },
        Op::MaskedMov { dst: 16, src: 8 },
        Op::MaskPop,
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 50,
            b: 9,
            skip: 19,
        },
        Op::MaskedMov { dst: 15, src: 7 },
        Op::EndIfExit { flag: 15, skip: 21 },
        Op::Mul {
            dst: 35,
            a: 50,
            b: 8,
        },
        Op::MaskPop,
        Op::Max {
            dst: 36,
            a: 35,
            b: 16,
        },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 36,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 5,
        },
        Op::LoopEnd { target: 8 },
        Op::Mov { dst: 40, src: 11 },
        Op::Mov { dst: 41, src: 11 },
        Op::Mov { dst: 42, src: 11 },
        Op::Mov { dst: 43, src: 11 },
    ];
    body.extend(stores(40));
    let consts = vec![
        (5, 1.0),
        (6, 8.0),
        (7, 0.0),
        (8, 2.0),
        (9, 4.0),
        (20, 0.5),
        (21, 0.25),
        (22, 0.125),
    ];
    let raw = frag(with_prologue(body), 56, consts, Vec::new());
    let converted = convert(&raw.ops);
    assert!(
        converted
            .iter()
            .any(|op| matches!(op, Op::IfCmp { a: 50, b: 6, .. })),
        "a depth-2 temp read after the pop must keep the if masked: {converted:?}"
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn folds_select_with_identical_arms_and_a_constant_condition() {
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::Select {
                dst: 20,
                cond: 1,
                t: 2,
                f: 2,
            },
            Op::Select {
                dst: 21,
                cond: 3,
                t: 2,
                f: 4,
            },
            Op::Select {
                dst: 22,
                cond: 5,
                t: 2,
                f: 4,
            },
            Op::Select {
                dst: 23,
                cond: 1,
                t: 2,
                f: 4,
            },
        ],
        num_regs: 24,
        const_inits: vec![(3, 0.0), (5, f32::from_bits(u32::MAX))],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::fold_constants(&mut shader, &mut super::Scratch::default());
    assert!(
        matches!(shader.ops[0], Op::Mov { dst: 20, src: 2 }),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(shader.ops[1], Op::Mov { dst: 21, src: 4 }),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(shader.ops[2], Op::Mov { dst: 22, src: 2 }),
        "{:?}",
        shader.ops
    );
    assert!(
        matches!(shader.ops[3], Op::Select { dst: 23, .. }),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn coalesces_adjacent_selects_into_a_vec_select() {
    let run = vec![
        Op::Select {
            dst: 20,
            cond: 10,
            t: 30,
            f: 40,
        },
        Op::Select {
            dst: 21,
            cond: 10,
            t: 31,
            f: 41,
        },
        Op::Select {
            dst: 22,
            cond: 10,
            t: 32,
            f: 42,
        },
    ];
    let out = super::vectorize_runs(&run);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(
        matches!(
            out[0],
            Op::VecSelect {
                count: 3,
                dst: 20,
                cond: 10,
                t: 30,
                f: 40
            }
        ),
        "{out:?}"
    );

    // A condition lane inside the destination range would be re-read after its own write.
    let clobbering = vec![
        Op::Select {
            dst: 20,
            cond: 21,
            t: 30,
            f: 40,
        },
        Op::Select {
            dst: 21,
            cond: 21,
            t: 31,
            f: 41,
        },
    ];
    assert_eq!(super::vectorize_runs(&clobbering).len(), 2);

    // Arms that are not contiguous ranges cannot become one vector read.
    let ragged = vec![
        Op::Select {
            dst: 20,
            cond: 10,
            t: 30,
            f: 40,
        },
        Op::Select {
            dst: 21,
            cond: 10,
            t: 33,
            f: 41,
        },
    ];
    assert_eq!(super::vectorize_runs(&ragged).len(), 2);

    // Different conditions cannot share one select.
    let split = vec![
        Op::Select {
            dst: 20,
            cond: 10,
            t: 30,
            f: 40,
        },
        Op::Select {
            dst: 21,
            cond: 11,
            t: 31,
            f: 41,
        },
    ];
    assert_eq!(super::vectorize_runs(&split).len(), 2);
}

#[test]
pub(super) fn coalesced_selects_match_the_unoptimized_shader() {
    let body = vec![
        Op::Lt {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Select {
            dst: 20,
            cond: 10,
            t: 1,
            f: 2,
        },
        Op::Select {
            dst: 21,
            cond: 10,
            t: 2,
            f: 3,
        },
        Op::Select {
            dst: 22,
            cond: 10,
            t: 3,
            f: 4,
        },
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 21 },
        Op::StoreOutput { slot: 2, src: 22 },
        Op::StoreOutput { slot: 3, src: 4 },
    ];
    let raw = frag(with_prologue(body), 24, Vec::new(), Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "expected one vec3 select: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn packs_constant_select_arms_into_contiguous_tuples() {
    let consts = vec![(8, 3.0), (24, 4.0), (52, 1.0), (100, 2.0)];
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 52,
                f: 8,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 100,
                f: 24,
            },
            Op::Select {
                dst: 22,
                cond: 10,
                t: 8,
                f: 8,
            },
        ],
        num_regs: 101,
        const_inits: consts.clone(),
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::pack_select_tuples(&mut shader);
    let out = super::vectorize_runs(&shader.ops);
    assert_eq!(out.len(), 1, "{out:?}");
    let Op::VecSelect {
        count: 3,
        dst: 20,
        cond: 10,
        t,
        f,
    } = out[0]
    else {
        panic!("{out:?}");
    };
    assert_eq!(shader.num_regs, 107, "{:?}", shader.const_inits);
    assert_eq!(
        shader.const_inits[4..].to_vec(),
        vec![
            (t, 1.0),
            (t + 1, 2.0),
            (t + 2, 3.0),
            (f, 3.0),
            (f + 1, 4.0),
            (f + 2, 3.0)
        ]
    );

    // An arm that is not a draw constant keeps the scalar selects.
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 50,
                f: 8,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 100,
                f: 24,
            },
        ],
        num_regs: 101,
        const_inits: consts,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::pack_select_tuples(&mut shader);
    assert_eq!(shader.ops.len(), 2, "{:?}", shader.ops);
    assert_eq!(shader.num_regs, 101);

    // An arm that already reads consecutive registers needs no packing of its own.
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::Select {
                dst: 25,
                cond: 10,
                t: 9,
                f: 25,
            },
            Op::Select {
                dst: 26,
                cond: 10,
                t: 13,
                f: 26,
            },
            Op::Select {
                dst: 27,
                cond: 10,
                t: 17,
                f: 27,
            },
        ],
        num_regs: 40,
        const_inits: vec![(9, 1.0), (13, 2.0), (17, 3.0)],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::pack_select_tuples(&mut shader);
    let out = super::vectorize_runs(&shader.ops);
    assert_eq!(out.len(), 1, "{out:?}");
    assert!(
        matches!(
            out[0],
            Op::VecSelect {
                count: 3,
                dst: 25,
                cond: 10,
                t: 40,
                f: 25
            }
        ),
        "{out:?}"
    );

    // A trailing select whose arms do not pack must not stop the packable prefix from fusing.
    let mut shader = CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops: vec![
            Op::Select {
                dst: 20,
                cond: 10,
                t: 52,
                f: 8,
            },
            Op::Select {
                dst: 21,
                cond: 10,
                t: 100,
                f: 24,
            },
            Op::Select {
                dst: 22,
                cond: 10,
                t: 8,
                f: 8,
            },
            Op::Select {
                dst: 23,
                cond: 10,
                t: 50,
                f: 8,
            },
        ],
        num_regs: 101,
        const_inits: vec![(8, 3.0), (24, 4.0), (52, 1.0), (100, 2.0)],
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    super::pack_select_tuples(&mut shader);
    let out = super::vectorize_runs(&shader.ops);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(
        matches!(
            out[0],
            Op::VecSelect {
                count: 3,
                dst: 20,
                cond: 10,
                ..
            }
        ),
        "{out:?}"
    );
    assert!(
        matches!(
            out[1],
            Op::Select {
                dst: 23,
                cond: 10,
                ..
            }
        ),
        "{out:?}"
    );
}

#[test]
pub(super) fn packed_constant_select_arms_match_the_unoptimized_shader() {
    // `if (c) { p.x = 1.0; p.y = 2.0; p.z = 3.0; }` on a loop-local `vec3 p`. The three
    // constants are not consecutive registers, so the selects only coalesce after packing.
    let vs = "#version 300 es\nin vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = r#"#version 300 es
            precision mediump float;
            uniform float u_n;
            out vec4 fragColor;
            void main() {
                float a = 1.0;
                float d = 0.5;
                float b = 2.0;
                float e = 0.25;
                float c = 3.0;
                vec3 v = vec3(0.0);
                for (float i = 0.0; i < u_n; i += 1.0) {
                    vec3 p = vec3(0.0);
                    float s = gl_FragCoord.x;
                    if (s < 8.0) { p.x = a; p.y = b; p.z = c; }
                    v += p + vec3(s, 0.0, 0.0);
                }
                fragColor = vec4(v.x, v.y, v.z, d + e);
            }
        "#;
    let vs_raw = crate::shader::glsl::compile_stage(
        vs,
        ShaderStage::Vertex,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("vertex compiles");
    let fs_raw = crate::shader::glsl::compile_stage(
        fs,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("fragment compiles");
    let linked = crate::shader::link::link_raw(vs_raw, fs_raw, &[]).expect("links");
    let optimized = differential(linked.fs, &[4.0], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecSelect { count: 3, .. })),
        "the component selects should coalesce after packing: {:?}",
        optimized.ops
    );
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Select { .. })),
        "no scalar select should survive: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn break_gate_loop_conversion_matches_the_unoptimized_shader() {
    // A `keep` flag guards the loop tail, so the tail sits under a nested mask level while the
    // loop-local if converts. Its depth-2 temporaries are only read in their own block.
    let vs = "#version 300 es\nin vec2 a_pos; void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }";
    let fs = r#"#version 300 es
            precision mediump float;
            uniform float u_n;
            out vec4 fragColor;
            void main() {
                float acc = 0.0;
                for (float i = 0.0; i < u_n; i += 1.0) {
                    float s = gl_FragCoord.x;
                    if (s < 8.0) { s = 2.0; }
                    bool keep = true;
                    if (s > 4.0) { keep = false; }
                    if (keep) {
                        float d = max(s * 2.0, s);
                        acc += d;
                    }
                }
                fragColor = vec4(acc, 0.0, 0.0, 1.0);
            }
        "#;
    let vs_raw = crate::shader::glsl::compile_stage(
        vs,
        ShaderStage::Vertex,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("vertex compiles");
    let fs_raw = crate::shader::glsl::compile_stage(
        fs,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("fragment compiles");
    let linked = crate::shader::link::link_raw(vs_raw, fs_raw, &[]).expect("links");
    let optimized = differential(linked.fs, &[4.0], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. })),
        "the loop-local if under the break gate should convert: {:?}",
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

#[test]
pub(super) fn propagates_a_vector_move_into_its_vector_readers() {
    let ops = vec![
        Op::VecMov {
            count: 3,
            dst: 30,
            src: 10,
        },
        Op::Dot3 {
            dst: 20,
            a: 30,
            b: 30,
        },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 40,
            a: 30,
            s: 5,
        },
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 41,
            a: 40,
            b: 6,
        },
    ];
    let mut propagated = ops.clone();
    super::propagate_copies(&mut propagated, &mut super::Scratch::default());
    assert!(
        matches!(propagated[1], Op::Dot3 { a: 10, b: 10, .. }),
        "{propagated:?}"
    );
    assert!(
        matches!(propagated[2], Op::VecBinS { a: 10, .. }),
        "{propagated:?}"
    );
    let dead = super::eliminate_dead_ops(propagated, 64, &mut super::RegRefs::default());
    assert!(
        !dead.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{dead:?}"
    );

    // A write to any copied lane breaks the chain for the whole range.
    let mut blocked = ops.clone();
    blocked.insert(1, Op::Mov { dst: 11, src: 7 });
    super::propagate_copies(&mut blocked, &mut super::Scratch::default());
    assert!(
        matches!(blocked[2], Op::Dot3 { a: 30, b: 30, .. }),
        "{blocked:?}"
    );

    // A partially aliased range stays put rather than becoming a non-contiguous read.
    let mut partial = vec![
        Op::Mov { dst: 30, src: 10 },
        Op::Mov { dst: 31, src: 11 },
        Op::Dot3 {
            dst: 20,
            a: 30,
            b: 30,
        },
    ];
    super::propagate_copies(&mut partial, &mut super::Scratch::default());
    assert!(matches!(partial[2], Op::Dot3 { a: 30, .. }), "{partial:?}");

    // A contiguous range that would land inside the destination must stay put: this op writes
    // the very lanes the substituted read would then observe.
    let mut inside = vec![
        Op::Mov { dst: 22, src: 19 },
        Op::Mov { dst: 23, src: 20 },
        Op::Mov { dst: 24, src: 21 },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 3,
            dst: 20,
            a: 22,
            b: 30,
        },
    ];
    super::propagate_copies(&mut inside, &mut super::Scratch::default());
    assert!(matches!(inside[3], Op::VecBin { a: 22, .. }), "{inside:?}");
}

/// Register assignment for one unrolled directional-search reduction over `count` candidates.
pub(super) struct ReductionLayout {
    dir: u16,
    cand: u16,
    initial: u16,
    score: u16,
    running: u16,
    dot: u16,
    cond: u16,
    dst: u16,
    num_regs: u16,
}

pub(super) fn reduction_layout(count: u16, initial_is_dst: bool) -> ReductionLayout {
    let dir = 0;
    let cand = dir + 3;
    if initial_is_dst {
        let score = cand + 3 * count;
        let running = score + 1;
        let dot = running + 1;
        let cond = dot + 1;
        let dst = cond + 1;
        ReductionLayout {
            dir,
            cand,
            initial: dst,
            score,
            running,
            dot,
            cond,
            dst,
            num_regs: dst + 3,
        }
    } else {
        let initial = cand + 3 * count;
        let score = initial + 3;
        let running = score + 1;
        let dot = running + 1;
        let cond = dot + 1;
        let dst = cond + 1;
        ReductionLayout {
            dir,
            cand,
            initial,
            score,
            running,
            dot,
            cond,
            dst,
            num_regs: dst + 3,
        }
    }
}

pub(super) fn reduction_chain(layout: &ReductionLayout, count: u16, cmp: CmpOp) -> Vec<Op> {
    let mut ops = Vec::new();
    for k in 0..count {
        let cand = layout.cand + 3 * k;
        let prev = if k == 0 { layout.score } else { layout.running };
        ops.push(Op::Dot3 {
            dst: layout.dot,
            a: layout.dir,
            b: cand,
        });
        ops.push(super::cmp_op(cmp, layout.cond, layout.dot, prev));
        if k + 1 < count {
            ops.push(Op::Select {
                dst: layout.running,
                cond: layout.cond,
                t: layout.dot,
                f: prev,
            });
        }
        let prior = if k == 0 { layout.initial } else { layout.dst };
        ops.push(Op::VecSelect {
            count: 3,
            dst: layout.dst,
            cond: layout.cond,
            t: cand,
            f: prior,
        });
    }
    ops
}

pub(super) fn reduction_prologue(layout: &ReductionLayout, count: u16) -> Vec<Op> {
    let mut regs = Vec::new();
    regs.extend(layout.dir..layout.dir + 3);
    regs.extend(layout.cand..layout.cand + 3 * count);
    if layout.initial == layout.dst {
        regs.extend(layout.dst..layout.dst + 3);
    } else {
        regs.extend(layout.initial..layout.initial + 3);
    }
    regs.push(layout.score);
    regs.into_iter()
        .map(|dst| Op::LoadInput { dst, slot: dst })
        .collect()
}

pub(super) fn reduction_inputs(num_regs: u16, score: u16) -> Vec<Lane16> {
    (0..num_regs)
        .map(|r| {
            lanes(move |i| {
                if r == score {
                    0.0
                } else {
                    ((i as i32 * 7 + r as i32 * 13) % 19) as f32 * 0.25 - 2.0
                }
            })
        })
        .collect()
}

pub(super) fn reduction_raw(layout: &ReductionLayout, count: u16, cmp: CmpOp) -> RawShader {
    let mut body = reduction_prologue(layout, count);
    body.extend(reduction_chain(layout, count, cmp));
    body.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: layout.dst + c,
    }));
    frag(body, layout.num_regs, Vec::new(), Vec::new())
}

#[test]
pub(super) fn fuses_argmax_dot_chain_into_arg_dot3() {
    let layout = reduction_layout(3, true);
    let inputs = reduction_inputs(layout.num_regs, layout.score);
    let optimized = differential(
        reduction_raw(&layout, 3, CmpOp::Gt),
        &[],
        &inputs,
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                count: 3,
                cmp: CmpOp::Gt,
                ..
            }
        )),
        "{:?}",
        optimized.ops
    );
    assert!(!optimized
        .ops
        .iter()
        .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
}

#[test]
pub(super) fn fuses_argmax_dot_chain_with_separate_initial_vector() {
    let layout = reduction_layout(3, false);
    let inputs = reduction_inputs(layout.num_regs, layout.score);
    let optimized = differential(
        reduction_raw(&layout, 3, CmpOp::Gt),
        &[],
        &inputs,
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                count: 3,
                cmp: CmpOp::Gt,
                ..
            }
        )),
        "{:?}",
        optimized.ops
    );
    let arg_dst = optimized
        .ops
        .iter()
        .find_map(|op| match *op {
            Op::ArgDot3 { dst, .. } => Some(dst),
            _ => None,
        })
        .expect("the chain fuses into an ArgDot3");
    // The seed copy now coalesces onto its dead source, so the `ArgDot3` destination is the
    // prologue's input-loaded initial vector; a surviving `VecMov` seed is equally valid.
    let seed_from_input = optimized.ops.iter().any(|op| match *op {
        Op::LoadInput { dst, .. } | Op::VecLoadInput { dst, .. } => dst == arg_dst,
        _ => false,
    });
    assert!(
        seed_from_input
            || optimized
                .ops
                .iter()
                .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "{:?}",
        optimized.ops
    );
    assert!(!optimized
        .ops
        .iter()
        .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
}

#[test]
pub(super) fn fuses_argmin_dot_chain_with_lt() {
    let layout = reduction_layout(3, true);
    let inputs = reduction_inputs(layout.num_regs, layout.score);
    let optimized = differential(
        reduction_raw(&layout, 3, CmpOp::Lt),
        &[],
        &inputs,
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                count: 3,
                cmp: CmpOp::Lt,
                ..
            }
        )),
        "{:?}",
        optimized.ops
    );
    assert!(!optimized
        .ops
        .iter()
        .any(|op| matches!(op, Op::Dot3 { .. } | Op::VecSelect { .. })));
}

#[test]
pub(super) fn fuses_a_longer_argmax_dot_chain() {
    let layout = reduction_layout(4, false);
    let inputs = reduction_inputs(layout.num_regs, layout.score);
    let optimized = differential(
        reduction_raw(&layout, 4, CmpOp::Gt),
        &[],
        &inputs,
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::ArgDot3 { count: 4, .. })),
        "{:?}",
        optimized.ops
    );
}

pub(super) fn fused(ops: Vec<Op>, num_regs: u16) -> Vec<Op> {
    let mut ops = ops;
    super::reduction::fuse(&mut ops, num_regs as usize);
    ops
}

#[test]
pub(super) fn reduction_refuses_when_the_running_score_is_read_after_the_chain() {
    let layout = reduction_layout(3, true);
    let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
    ops.push(Op::StoreOutput {
        slot: 3,
        src: layout.running,
    });
    let out = fused(ops, layout.num_regs);
    assert!(
        !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn reduction_refuses_when_the_direction_overlaps_the_output() {
    let layout = reduction_layout(3, true);
    let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
    for op in &mut ops {
        if let Op::Dot3 { a, .. } = op {
            *a = layout.dst;
        }
    }
    let out = fused(ops, layout.num_regs);
    assert!(
        !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn reduction_refuses_a_jump_into_the_middle_of_the_chain() {
    let layout = reduction_layout(3, true);
    let mut ops = reduction_chain(&layout, 3, CmpOp::Gt);
    ops.push(Op::Jump { target: 1 });
    let out = fused(ops, layout.num_regs);
    assert!(
        !out.iter().any(|op| matches!(op, Op::ArgDot3 { .. })),
        "{out:?}"
    );
}

pub(super) fn compiled(ops: Vec<Op>, num_regs: u16, consts: Vec<(u16, f32)>) -> CompiledShader {
    CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs: num_regs as usize,
        const_inits: consts,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    }
}

pub(super) fn constant_mov_body() -> Vec<Op> {
    let mut ops = vec![
        Op::Mov { dst: 0, src: 3 },
        Op::Mov { dst: 1, src: 5 },
        Op::Mov { dst: 2, src: 7 },
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 0,
            s: 8,
        },
    ];
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 10 + c,
    }));
    ops
}

pub(super) fn constant_movs() -> Vec<(u16, f32)> {
    vec![(3, 1.5), (5, -2.0), (7, 0.25), (8, 2.0)]
}

#[test]
pub(super) fn op_stays_within_the_twelve_byte_budget() {
    assert_eq!(core::mem::size_of::<Op>(), 12);
}

#[test]
pub(super) fn fuses_a_compiled_directional_search() {
    let fs = r#"
            precision mediump float;
            varying vec3 v_dir;
            varying vec3 v_c0;
            varying vec3 v_c1;
            varying vec3 v_c2;
            void main() {
                vec3 bestv = v_c0;
                float best = -1e9;
                float d0 = dot(v_dir, v_c0);
                if (d0 > best) { best = d0; bestv = v_c0; }
                float d1 = dot(v_dir, v_c1);
                if (d1 > best) { best = d1; bestv = v_c1; }
                float d2 = dot(v_dir, v_c2);
                if (d2 > best) { best = d2; bestv = v_c2; }
                gl_FragColor = vec4(bestv, 1.0);
            }
        "#;
    let raw = crate::shader::glsl::compile_stage(
        fs,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl1,
    )
    .expect("compiles");
    let inputs: Vec<Lane16> = (0..16)
        .map(|s: i32| lanes(move |i| ((i as i32 * 5 + s * 11) % 13) as f32 * 0.2 - 1.2))
        .collect();
    let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::ArgDot3 { count: 3, .. })),
        "{:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn packs_constant_movs_into_one_vec_mov() {
    let before = compiled(constant_mov_body(), 13, constant_movs());
    let mut after = before.clone();
    super::reduction::pack_const_movs(&mut after);
    assert!(
        after
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "{:?}",
        after.ops
    );
    assert!(
        !after.ops.iter().any(|op| matches!(op, Op::Mov { .. })),
        "{:?}",
        after.ops
    );

    let (plain, alive_plain) = run_fragment(&before, &[], &[], Lane16::all_ones());
    let (packed, alive_packed) = run_fragment(&after, &[], &[], Lane16::all_ones());
    assert_eq!(bits(alive_plain), bits(alive_packed));
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            assert_eq!(
                bits(plain[slot][c]),
                bits(packed[slot][c]),
                "slot {slot} channel {c}"
            );
        }
    }
}

#[test]
pub(super) fn pack_const_movs_refuses_a_non_constant_source() {
    let mut ops = constant_mov_body();
    ops[1] = Op::Mov { dst: 1, src: 9 };
    let mut shader = compiled(ops, 13, constant_movs());
    super::reduction::pack_const_movs(&mut shader);
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{:?}",
        shader.ops
    );
}

/// Runs two hand-built shaders through the VM and requires bit-identical output.
pub(super) fn same_vm_output(a: &CompiledShader, b: &CompiledShader, inputs: &[Lane16]) {
    let (oa, aa) = run_fragment(a, &[], inputs, Lane16::all_ones());
    let (ob, ab) = run_fragment(b, &[], inputs, Lane16::all_ones());
    assert_eq!(bits(aa), bits(ab), "surviving lanes differ");
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4usize {
            assert_eq!(
                bits(oa[slot][c]),
                bits(ob[slot][c]),
                "slot {slot} channel {c}"
            );
        }
    }
}

pub(super) fn reduce_inputs(n: u16) -> Vec<Lane16> {
    (0..n as i32)
        .map(|r| lanes(move |i| ((i as i32 * 5 + r * 11) % 17) as f32 * 0.25 - 2.0))
        .collect()
}

pub(super) fn combine(is_min: bool, dst: u16, a: u16, b: u16) -> Op {
    if is_min {
        Op::Min { dst, a, b }
    } else {
        Op::Max { dst, a, b }
    }
}

/// `max`/`min` over `count` dot products of one direction and contiguous candidates, either
/// as an interleaved left fold or as a balanced tree. Returns `(ops, result, intermediates)`.
pub(super) fn reduce_ops(count: u16, is_min: bool, tree: bool) -> (Vec<Op>, u16, Vec<u16>) {
    let (dir, base) = (0u16, 3u16);
    let mut ops: Vec<Op> = (0..(3 + 3 * count))
        .map(|r| Op::LoadInput { dst: r, slot: r })
        .collect();
    let mut next = base + 3 * count;
    let mut intermediates = Vec::new();
    let mut level = Vec::new();
    for k in 0..count {
        ops.push(Op::Dot3 {
            dst: next,
            a: dir,
            b: base + 3 * k,
        });
        level.push(next);
        intermediates.push(next);
        next += 1;
    }
    if tree {
        while level.len() > 1 {
            let mut up = Vec::new();
            let mut i = 0;
            while i < level.len() {
                if i + 1 < level.len() {
                    ops.push(combine(is_min, next, level[i], level[i + 1]));
                    up.push(next);
                    intermediates.push(next);
                    next += 1;
                    i += 2;
                } else {
                    up.push(level[i]);
                    i += 1;
                }
            }
            level = up;
        }
    } else {
        let mut acc = level[0];
        for (k, &dot) in level.iter().enumerate().skip(1) {
            let _ = k;
            ops.push(combine(is_min, next, acc, dot));
            intermediates.push(next);
            acc = next;
            next += 1;
        }
        level = vec![acc];
    }
    (ops, level[0], intermediates)
}

#[test]
pub(super) fn fuses_linear_and_tree_dot_reductions() {
    let cases = [
        (2u16, false, false),
        (3, false, false),
        (4, false, true),
        (3, true, false),
        (4, true, true),
    ];
    for (count, is_min, tree) in cases {
        let (mut ops, dst, _) = reduce_ops(count, is_min, tree);
        ops.push(Op::StoreOutput { slot: 0, src: dst });
        let before = compiled(ops, 40, Vec::new());
        let mut after = before.clone();
        super::reduction::fuse(&mut after.ops, after.num_regs);
        let fused = after.ops.iter().find_map(|op| match *op {
            Op::ReduceDot3 {
                count: c,
                is_min: m,
                dst: d,
                ..
            } => Some((c, m, d)),
            _ => None,
        });
        assert_eq!(fused, Some((count as u8, is_min, dst)), "{:?}", after.ops);
        assert!(!after
            .ops
            .iter()
            .any(|op| matches!(op, Op::Dot3 { .. } | Op::Max { .. } | Op::Min { .. })));
        let inputs = reduce_inputs(3 + 3 * count);
        same_vm_output(&before, &after, &inputs);
    }
}

#[test]
pub(super) fn dot_reduction_refuses_a_live_intermediate() {
    let (mut ops, dst, intermediates) = reduce_ops(3, false, false);
    ops.push(Op::StoreOutput { slot: 0, src: dst });
    ops.push(Op::StoreOutput {
        slot: 1,
        src: intermediates[0],
    });
    let mut shader = compiled(ops, 40, Vec::new());
    super::reduction::fuse(&mut shader.ops, shader.num_regs);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::ReduceDot3 { .. })),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn dot_reduction_refuses_a_jump_into_the_chain() {
    let (mut ops, dst, _) = reduce_ops(3, false, false);
    ops.push(Op::StoreOutput { slot: 0, src: dst });
    let inside = ops
        .iter()
        .position(|op| matches!(op, Op::Dot3 { .. }))
        .expect("the chain has a Dot3") as u32
        + 1;
    ops.push(Op::Jump { target: inside });
    let mut shader = compiled(ops, 40, Vec::new());
    super::reduction::fuse(&mut shader.ops, shader.num_regs);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::ReduceDot3 { .. })),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn dot_reduction_refuses_when_the_direction_overlaps_the_output() {
    let (mut ops, dst, _) = reduce_ops(3, false, false);
    for op in &mut ops {
        if let Op::Dot3 { a, .. } = op {
            *a = dst;
        }
    }
    ops.push(Op::StoreOutput { slot: 0, src: dst });
    let mut shader = compiled(ops, 40, Vec::new());
    super::reduction::fuse(&mut shader.ops, shader.num_regs);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::ReduceDot3 { .. })),
        "{:?}",
        shader.ops
    );
}

pub(super) fn masked_clear_body(skip: u32, src: u16) -> Vec<Op> {
    vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Gt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip },
        Op::MaskedMov { dst: 3, src },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 3 },
    ]
}

#[test]
pub(super) fn fuses_masked_clear_into_one_op() {
    let before = compiled(
        masked_clear_body(4, 4),
        8,
        vec![(2, 0.0), (4, 0.0), (3, 0.5)],
    );
    let mut after = before.clone();
    super::reduction::fuse_masked_clears(&mut after);
    assert!(
        after
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedClearIf { dst: 3, cond: 1 })),
        "{:?}",
        after.ops
    );
    assert_eq!(after.ops.len(), before.ops.len() - 2, "{:?}", after.ops);
    let inputs = vec![lanes(|i| i as f32 - 7.5)];
    same_vm_output(&before, &after, &inputs);
}

#[test]
pub(super) fn masked_clear_refuses_a_non_zero_source() {
    let mut shader = compiled(
        masked_clear_body(4, 4),
        8,
        vec![(2, 0.0), (4, 1.0), (3, 0.5)],
    );
    super::reduction::fuse_masked_clears(&mut shader);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedClearIf { .. })),
        "{:?}",
        shader.ops
    );
}

#[test]
pub(super) fn masked_clear_refuses_a_jump_into_the_window() {
    let mut ops = masked_clear_body(4, 4);
    ops.push(Op::Jump { target: 4 });
    let mut shader = compiled(ops, 8, vec![(2, 0.0), (4, 0.0), (3, 0.5)]);
    super::reduction::fuse_masked_clears(&mut shader);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedClearIf { .. })),
        "{:?}",
        shader.ops
    );

    let mut ops = masked_clear_body(5, 4);
    ops.push(Op::Jump { target: 0 });
    let mut shader = compiled(ops, 8, vec![(2, 0.0), (4, 0.0), (3, 0.5)]);
    super::reduction::fuse_masked_clears(&mut shader);
    assert!(
        !shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedClearIf { .. })),
        "{:?}",
        shader.ops
    );
}

pub(super) fn seed_consts(
    seed: [f32; 3],
    dir: Option<[f32; 3]>,
    score: Option<f32>,
) -> Vec<(u16, f32)> {
    let mut consts = vec![
        (3, 0.0),
        (4, 1.0),
        (5, 0.0),
        (6, 0.0),
        (7, 0.0),
        (8, 1.0),
        (9, 0.0),
        (10, 0.0),
        (11, 1.0),
        (30, seed[0]),
        (31, seed[1]),
        (32, seed[2]),
    ];
    if let Some(dir) = dir {
        consts.extend([(0, dir[0]), (1, dir[1]), (2, dir[2])]);
    }
    if let Some(score) = score {
        consts.push((20, score));
    }
    consts
}

pub(super) fn seed_ops(load_dir: bool, score: u16) -> Vec<Op> {
    let mut ops = Vec::new();
    if load_dir {
        ops.extend((0..3u16).map(|r| Op::LoadInput { dst: r, slot: r }));
    }
    ops.push(Op::VecMov {
        count: 3,
        dst: 40,
        src: 30,
    });
    ops.push(Op::ArgDot3 {
        dst: 40,
        dir: 0,
        base: 3,
        score,
        count: 2,
        cmp: CmpOp::Gt,
    });
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    ops
}

#[test]
pub(super) fn self_seeds_arg_dot3_from_a_preceding_dot3() {
    let mut ops = seed_ops(true, 20);
    ops.insert(
        3,
        Op::Dot3 {
            dst: 20,
            a: 0,
            b: 30,
        },
    );
    let before = compiled(ops, 48, seed_consts([1.0, 0.0, 0.0], None, None));
    let mut after = before.clone();
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                count: 3,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
    assert!(
        !after.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{:?}",
        after.ops
    );
    let inputs: Vec<Lane16> = (0..3)
        .map(|r: i32| lanes(move |i| ((i as i32 * 3 + r * 7) % 11) as f32 * 0.2 - 1.0))
        .collect();
    same_vm_output(&before, &after, &inputs);
}

#[test]
pub(super) fn self_seeds_arg_dot3_from_a_constant_direction() {
    // dir = (0, 1, 0) and seed = (1, 0, 0) give dot == 0.0, so no `Dot3` is needed.
    let before = compiled(
        seed_ops(false, 20),
        48,
        seed_consts([1.0, 0.0, 0.0], Some([0.0, 1.0, 0.0]), Some(0.0)),
    );
    let mut after = before.clone();
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                count: 3,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
    same_vm_output(&before, &after, &[]);
}

#[test]
pub(super) fn self_seed_refuses_a_mismatched_score() {
    let before = compiled(
        seed_ops(false, 20),
        48,
        seed_consts([1.0, 0.0, 0.0], Some([0.0, 1.0, 0.0]), Some(5.0)),
    );
    let mut after = before.clone();
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        !after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
    assert!(
        after
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "{:?}",
        after.ops
    );
}

#[test]
pub(super) fn self_seeds_arg_dot3_from_a_unit_axis_seed() {
    // `best = vec3(0, 1, 0); bestDot = dot(dir, best)` folds to `dir.y`, so `score == dir + 1`.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecMov {
            count: 3,
            dst: 40,
            src: 30,
        },
        Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: 1,
            count: 3,
            cmp: CmpOp::Gt,
        },
    ];
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    let before = compiled(ops, 48, seed_consts([0.0, 1.0, 0.0], None, None));
    let mut after = before.clone();
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                count: 4,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
    assert!(
        !after.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{:?}",
        after.ops
    );
    let inputs: Vec<Lane16> = (0..3)
        .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
        .collect();
    same_vm_output(&before, &after, &inputs);
}

#[test]
pub(super) fn self_seed_refuses_a_non_unit_axis_seed() {
    // `vec3(0, 2, 0)` does not fold to a single direction component.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecMov {
            count: 3,
            dst: 40,
            src: 30,
        },
        Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: 1,
            count: 3,
            cmp: CmpOp::Gt,
        },
    ];
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    let mut after = compiled(ops, 48, seed_consts([0.0, 2.0, 0.0], None, None));
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        !after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
    assert!(
        after
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "{:?}",
        after.ops
    );
}

#[test]
pub(super) fn self_seed_refuses_a_unit_axis_with_the_wrong_score_register() {
    // `init = (0, 1, 0)` but `score` is `dir.x`, not `dir.y`.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::VecMov {
            count: 3,
            dst: 40,
            src: 30,
        },
        Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: 0,
            count: 3,
            cmp: CmpOp::Gt,
        },
    ];
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    let mut after = compiled(ops, 48, seed_consts([0.0, 1.0, 0.0], None, None));
    super::reduction::self_seed_arg_dot3(&mut after);
    assert!(
        !after.ops.iter().any(|op| matches!(
            op,
            Op::ArgDot3 {
                score: u16::MAX,
                ..
            }
        )),
        "{:?}",
        after.ops
    );
}

#[test]
pub(super) fn compiled_loop_seed_copies_are_adjacent_to_arg_dot3() {
    // The raymarch loop shape from `vgpu/raymarched-fractal`: a six-way directional search
    // inside an outer loop. `fuse` leaves a dead `Mov { dst: bestDot, src: p.y }` between each
    // seed `VecMov` and its `ArgDot3`; `eliminate_dead_ops` must drop it before `self_seed`.
    let fs = r#"
            precision mediump float;
            uniform vec3 u_ro;
            uniform vec3 u_rd;
            uniform vec3 u_v1;
            uniform vec3 u_v2;
            uniform vec3 u_v3;
            varying vec2 v_uv;
            void main() {
                vec3 ro = u_ro;
                vec3 rd = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
                float t = 0.0;
                float acc = 0.0;
                vec3 p = ro;
                for (int i = 0; i < 64; i++) {
                    p = ro + rd * t;
                    for (int k = 0; k < 6; k++) {
                        vec3 best = vec3(0.0, 1.0, 0.0);
                        float bestDot = dot(p, best);
                        float d1 = dot(p, u_v1); if (d1 > bestDot) { bestDot = d1; best = u_v1; }
                        float d2 = dot(p, u_v2); if (d2 > bestDot) { bestDot = d2; best = u_v2; }
                        float d3 = dot(p, u_v3); if (d3 > bestDot) { bestDot = d3; best = u_v3; }
                        p = p * 2.0 - best;
                    }
                    float d = length(p) - 1.0;
                    if (d < 0.001) break;
                    t += d;
                    acc += d;
                }
                gl_FragColor = vec4(acc, p.x, p.y, 1.0);
            }
        "#;
    let mut raw = crate::shader::glsl::compile_stage(
        fs,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl1,
    )
    .expect("compiles");
    // `vgpu/raymarched-fractal` hard-codes its candidate directions. Give this compiled shader
    // the same immutable-constant candidates so the `ArgDot3` base block is known at opt time.
    let offset = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .map(|u| u.offset)
    };
    let candidates = [
        (offset("u_v1"), [0.6f32, 0.8, 0.0]),
        (offset("u_v2"), [0.0, 0.6, 0.8]),
        (offset("u_v3"), [0.8, 0.0, 0.6]),
    ];
    let const_value = |off: u16| -> Option<f32> {
        candidates.iter().find_map(|&(start, v)| {
            start
                .filter(|&s| off >= s && off < s + 3)
                .map(|s| v[(off - s) as usize])
        })
    };
    let moved: Vec<(u16, f32)> = raw
        .uniform_inits
        .iter()
        .filter_map(|&(r, off)| const_value(off).map(|v| (r, v)))
        .collect();
    raw.uniform_inits
        .retain(|&(_, off)| const_value(off).is_none());
    raw.const_inits.extend(moved);
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    let args = optimized
        .ops
        .iter()
        .filter(|op| matches!(op, Op::ArgDot3 { .. }))
        .count();
    assert_eq!(
        args, 6,
        "the six loop sites must fuse to ArgDot3: {:?}",
        optimized.ops
    );
    let seeded = optimized
        .ops
        .iter()
        .filter(|op| {
            matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        seeded, 6,
        "all six loop sites must self-seed: {:?}",
        optimized.ops
    );
    let seed_copy_left = optimized.ops.iter().enumerate().any(|(i, op)| {
        matches!(op, Op::VecMov { count: 3, .. })
            && matches!(optimized.ops.get(i + 1), Some(Op::ArgDot3 { .. }))
    });
    assert!(
        !seed_copy_left,
        "no per-site seed copy may remain before an ArgDot3: {:?}",
        optimized.ops
    );
}
