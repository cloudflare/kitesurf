// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer unit tests, third group: reduction self-seeding, LICM, powers, and specialization.

use super::*;

#[test]
pub(super) fn self_seed_reaches_all_loop_sites_behind_dead_seed_copies() {
    // Six loop sites shaped like `vgpu/raymarched-fractal`: each copies `vec3(0,1,0)` into the
    // accumulator, leaves a dead `Mov { dst, src: score }` between the copy and its `ArgDot3`,
    // and self-seeds only after `eliminate_dead_ops` removes that dead copy.
    let mut ops = vec![
        Op::LoadInput { dst: 10, slot: 0 },
        Op::LoadInput { dst: 11, slot: 1 },
        Op::LoadInput { dst: 12, slot: 2 },
        Op::Mov { dst: 20, src: 25 },
        Op::LoopLt {
            a: 20,
            b: 26,
            exit: 0,
        },
    ];
    for c in 0..4u16 {
        ops.push(Op::Mov {
            dst: 30 + c,
            src: 25,
        });
    }
    let loop_start = 4usize;
    for site in 0..6u16 {
        let dst = 100 + 4 * site;
        ops.push(Op::VecMov {
            count: 3,
            dst,
            src: 50,
        });
        ops.push(Op::Mov {
            dst: 70 + site,
            src: 11,
        });
        ops.push(Op::ArgDot3 {
            dst,
            dir: 10,
            base: 60,
            score: 11,
            count: 3,
            cmp: CmpOp::Gt,
        });
        for c in 0..3u16 {
            ops.push(Op::Add {
                dst: 30 + c,
                a: 30 + c,
                b: dst + c,
            });
        }
    }
    ops.push(Op::MaskedAdd {
        dst: 20,
        a: 20,
        b: 27,
    });
    let loop_end = ops.len();
    ops.push(Op::LoopEnd {
        target: loop_start as u32,
    });
    if let Op::LoopLt { exit, .. } = &mut ops[loop_start] {
        *exit = (loop_end + 1) as u32;
    }
    ops.extend(stores(30));
    let consts = vec![
        (25, 0.0),
        (26, 6.0),
        (27, 1.0),
        (50, 0.0),
        (51, 1.0),
        (52, 0.0),
        (60, 0.6),
        (61, 0.8),
        (62, 0.0),
        (63, 0.0),
        (64, 0.6),
        (65, 0.8),
        (66, 0.8),
        (67, 0.0),
        (68, 0.6),
    ];
    let before = compiled(ops, 140, consts);
    let inputs: Vec<Lane16> = (0..3)
        .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
        .collect();
    // Negative control: without the dead-op pass the copy still separates the pair.
    let mut blind = before.clone();
    super::reduction::self_seed_arg_dot3(&mut blind);
    assert_eq!(
        blind
            .ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            ))
            .count(),
        0,
        "the dead copy must block self-seeding: {:?}",
        blind.ops
    );
    // The fixed pipeline order drops the dead copies first, so every site self-seeds.
    let mut fixed = before.clone();
    fixed.ops = super::eliminate_dead_ops(
        std::mem::take(&mut fixed.ops),
        fixed.num_regs,
        &mut super::RegRefs::default(),
    );
    super::reduction::self_seed_arg_dot3(&mut fixed);
    assert_eq!(
        fixed
            .ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::ArgDot3 {
                    score: u16::MAX,
                    ..
                }
            ))
            .count(),
        6,
        "all six loop sites must self-seed: {:?}",
        fixed.ops
    );
    assert!(
        !fixed
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecMov { count: 3, .. })),
        "the per-site seed copies must be gone: {:?}",
        fixed.ops
    );
    same_vm_output(&before, &fixed, &inputs);
}

/// One `VecMov{init}; ArgDot3{score: dir + 1}` site writing `dst..dst + 3`.
pub(super) fn unit_axis_site(dst: u16) -> Vec<Op> {
    vec![
        Op::VecMov {
            count: 3,
            dst,
            src: 30,
        },
        Op::ArgDot3 {
            dst,
            dir: 0,
            base: 3,
            score: 1,
            count: 3,
            cmp: CmpOp::Gt,
        },
    ]
}

#[test]
pub(super) fn self_seed_dedupes_identical_constant_blocks() {
    // Ten identical `[init, candidates..]` sites must share one 12-register packed block.
    let mut ops: Vec<Op> = (0..3u16)
        .map(|r| Op::LoadInput { dst: r, slot: r })
        .collect();
    for site in 0..10u16 {
        let dst = 40 + 4 * site;
        ops.extend(unit_axis_site(dst));
        ops.extend((0..3u16).map(|c| Op::StoreOutput {
            slot: c,
            src: dst + c,
        }));
    }
    let before = compiled(ops, 80, seed_consts([0.0, 1.0, 0.0], None, None));
    let mut after = before.clone();
    super::reduction::self_seed_arg_dot3(&mut after);
    let seeded = after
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
    assert_eq!(seeded, 10, "{:?}", after.ops);
    assert_eq!(
        after.const_inits.len() - before.const_inits.len(),
        12,
        "one shared (count + 1) * 3 block, not one per site"
    );
    assert_eq!(
        after.num_regs,
        before.num_regs + 12,
        "num_regs must stay small"
    );
    let inputs: Vec<Lane16> = (0..3)
        .map(|r: i32| lanes(move |i| ((i as i32 * 7 + r * 5) % 13) as f32 * 0.25 - 1.5))
        .collect();
    same_vm_output(&before, &after, &inputs);
}

#[test]
pub(super) fn self_seeds_a_loop_site_whose_constants_are_rematerialised() {
    // Inside a loop the compiler re-materialises `vec3(0, 1, 0)` into fresh registers from the
    // hoisted block, so `init` is written in `ops`; the block still holds one constant value.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
    ];
    ops.push(Op::Mov { dst: 2, src: 12 });
    ops.push(Op::LoopLt {
        a: 1,
        b: 5,
        exit: 12,
    });
    ops.push(Op::Mov { dst: 50, src: 30 });
    ops.push(Op::Mov { dst: 51, src: 31 });
    ops.push(Op::Mov { dst: 52, src: 32 });
    ops.push(Op::VecMov {
        count: 3,
        dst: 40,
        src: 50,
    });
    ops.push(Op::ArgDot3 {
        dst: 40,
        dir: 0,
        base: 3,
        score: 1,
        count: 3,
        cmp: CmpOp::Gt,
    });
    ops.push(Op::MaskedAdd {
        dst: 1,
        a: 1,
        b: 12,
    });
    ops.push(Op::LoopEnd { target: 3 });
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    let mut consts = seed_consts([0.0, 1.0, 0.0], None, None);
    // The loop-local copy is also declared at draw time with the same bits.
    consts.extend([(50, 0.0), (51, 1.0), (52, 0.0)]);
    let mut after = compiled(ops, 80, consts);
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
}

#[test]
pub(super) fn self_seed_refuses_a_loop_site_rematerialised_from_a_different_value() {
    // The loop overwrites `init` with a *different* constant, so it is not stable.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
    ];
    ops.push(Op::Mov { dst: 2, src: 12 });
    ops.push(Op::LoopLt {
        a: 1,
        b: 5,
        exit: 12,
    });
    ops.push(Op::Mov { dst: 50, src: 33 });
    ops.push(Op::Mov { dst: 51, src: 34 });
    ops.push(Op::Mov { dst: 52, src: 35 });
    ops.push(Op::VecMov {
        count: 3,
        dst: 40,
        src: 50,
    });
    ops.push(Op::ArgDot3 {
        dst: 40,
        dir: 0,
        base: 3,
        score: 1,
        count: 3,
        cmp: CmpOp::Gt,
    });
    ops.push(Op::MaskedAdd {
        dst: 1,
        a: 1,
        b: 12,
    });
    ops.push(Op::LoopEnd { target: 3 });
    ops.extend((0..3u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 40 + c,
    }));
    let mut consts = seed_consts([0.0, 1.0, 0.0], None, None);
    consts.extend([
        (33, 1.0),
        (34, 0.0),
        (35, 0.0),
        (50, 0.0),
        (51, 1.0),
        (52, 0.0),
    ]);
    let mut after = compiled(ops, 80, consts);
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
pub(super) fn fuses_a_compiled_max_of_dots() {
    let fs = r#"
            precision mediump float;
            varying vec3 v_dir;
            varying vec3 v_c0;
            varying vec3 v_c1;
            varying vec3 v_c2;
            varying vec3 v_c3;
            void main() {
                float m = max(max(dot(v_dir, v_c0), dot(v_dir, v_c1)),
                              max(dot(v_dir, v_c2), dot(v_dir, v_c3)));
                gl_FragColor = vec4(m, 0.0, 0.0, 1.0);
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
            .any(|op| matches!(op, Op::ReduceDot3 { count: 4, .. })),
        "{:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn pack_const_movs_refuses_a_jump_into_the_run() {
    let mut ops = constant_mov_body();
    ops.push(Op::Jump { target: 1 });
    let mut shader = compiled(ops, 13, constant_movs());
    super::reduction::pack_const_movs(&mut shader);
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::VecMov { .. })),
        "{:?}",
        shader.ops
    );
}

/// Compiles one fragment stage and returns it raw plus optimized, so a test can count ops on
/// both sides and still run the VM.
pub(super) fn compile_frag(src: &str) -> (RawShader, CompiledShader) {
    let api = crate::shader::ir::GlApi::WebGl1;
    let raw =
        crate::shader::glsl::compile_stage(src, ShaderStage::Fragment, api).expect("compiles");
    let optimized = optimize_and_verify(raw.clone()).expect("optimizer accepts the shader");
    (raw, optimized)
}

pub(super) fn pow_frag(exp: f32) -> String {
    format!(
        "precision highp float;
         void main() {{
             float x = gl_FragCoord.x * 0.03125;
             gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0);
         }}"
    )
}

#[test]
pub(super) fn reduce_const_pow_positive_half_integer_matches_vm() {
    let inputs = vec![lanes(|i| i as f32 / 16.0)];
    for exp in [1.5f32, 2.5, 0.25] {
        let source = format!(
            "precision highp float; varying float x; void main() {{ \
             gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
        );
        let (raw, shader) = compile_frag(&source);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })));
        assert!(!shader
            .ops
            .iter()
            .chain(&shader.setup_ops)
            .any(|op| matches!(op, Op::Pow { .. })));
        let (original, _) = run_fragment(&raw.unoptimized(), &[], &inputs, Lane16::all_ones());
        let (optimized, _) = run_fragment(&shader, &[], &inputs, Lane16::all_ones());
        for (a, b) in original[0][0]
            .to_array()
            .into_iter()
            .zip(optimized[0][0].to_array())
        {
            assert!((a - b).abs() < 1e-4, "pow({exp}): {a} vs {b}");
        }
        let uniform_source = format!(
            "precision highp float; uniform float x; void main() {{ \
             gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
        );
        let (uniform_raw, uniform_shader) = compile_frag(&uniform_source);
        assert!(!uniform_shader
            .ops
            .iter()
            .chain(&uniform_shader.setup_ops)
            .any(|op| matches!(op, Op::Pow { .. })));
        for x in [0.0, 0.3] {
            let (a, _) = run_fragment(
                &uniform_raw.clone().unoptimized(),
                &[x],
                &[],
                Lane16::all_ones(),
            );
            let (b, _) = run_fragment(&uniform_shader, &[x], &[], Lane16::all_ones());
            assert!((a[0][0].to_array()[0] - b[0][0].to_array()[0]).abs() < 1e-4);
        }
    }
    for exp in [-1.25f32, -0.25] {
        let (_, shader) = compile_frag(&pow_frag(exp));
        assert!(shader
            .ops
            .iter()
            .chain(&shader.setup_ops)
            .any(|op| matches!(op, Op::Pow { .. })));
    }
}

#[test]
pub(super) fn licm_hoists_pure_chain_out_of_nested_loops() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 7 },
            Op::Mov { dst: 6, src: 7 },
            Op::LoopLt {
                a: 1,
                b: 8,
                exit: 14,
            },
            Op::Add { dst: 2, a: 0, b: 9 },
            Op::Mul { dst: 3, a: 2, b: 9 },
            Op::Mov { dst: 4, src: 7 },
            Op::LoopLt {
                a: 4,
                b: 8,
                exit: 12,
            },
            Op::Mul { dst: 5, a: 3, b: 9 },
            Op::MaskedAdd { dst: 6, a: 6, b: 5 },
            Op::MaskedAdd { dst: 4, a: 4, b: 9 },
            Op::LoopEnd { target: 7 },
            Op::MaskedAdd { dst: 1, a: 1, b: 9 },
            Op::LoopEnd { target: 3 },
            Op::StoreOutput { slot: 0, src: 6 },
        ],
        10,
        vec![(7, 0.0), (8, 2.0), (9, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32 * 0.25)];
    let original = raw.clone().unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    super::verify(&optimized).expect("valid hoisted control flow");
    let first_loop = optimized
        .ops
        .iter()
        .position(|op| matches!(op, Op::LoopLt { .. }))
        .expect("loop");
    for dst in [2, 3, 5] {
        assert!(optimized.ops[..first_loop]
            .iter()
            .any(|op| super::op_writes_reg(op, dst)));
    }
    let (a, alive_a) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, alive_b) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(alive_a), bits(alive_b));
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
    differential(raw, &[], &inputs, Lane16::all_ones(), None);
}

#[test]
pub(super) fn licm_does_not_hoist_zero_trip_live_out() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 4 },
            Op::Mov { dst: 2, src: 0 },
            Op::LoopLt {
                a: 1,
                b: 4,
                exit: 7,
            },
            Op::Add { dst: 2, a: 0, b: 5 },
            Op::MaskedAdd { dst: 1, a: 1, b: 5 },
            Op::LoopEnd { target: 3 },
            Op::StoreOutput { slot: 0, src: 2 },
        ],
        6,
        vec![(4, 0.0), (5, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32)];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(matches!(optimized.ops[4], Op::Add { dst: 2, .. }));
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
    assert_eq!(bits(b[0][0]), bits(inputs[0]));
}

#[test]
pub(super) fn licm_preserves_divergent_loop_lanes() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 7, slot: 1 },
            Op::Mov { dst: 1, src: 8 },
            Op::Mov { dst: 3, src: 8 },
            Op::LoopLt {
                a: 1,
                b: 7,
                exit: 9,
            },
            Op::Add { dst: 2, a: 0, b: 9 },
            Op::MaskedAdd { dst: 3, a: 3, b: 2 },
            Op::MaskedAdd { dst: 1, a: 1, b: 9 },
            Op::LoopEnd { target: 4 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        10,
        vec![(8, 0.0), (9, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32 * 0.25), lanes(|i| (i % 3) as f32)];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(matches!(optimized.ops[4], Op::Add { dst: 2, .. }));
    for active in [
        Lane16::all_ones(),
        lanes(|i| {
            if i % 2 == 0 {
                f32::from_bits(u32::MAX)
            } else {
                0.0
            }
        }),
    ] {
        let (a, alive_a) = run_fragment(&original, &[], &inputs, active);
        let (b, alive_b) = run_fragment(&optimized, &[], &inputs, active);
        assert_eq!(bits(alive_a), bits(alive_b));
        assert_eq!(bits(a[0][0]), bits(b[0][0]));
    }
}

#[test]
pub(super) fn licm_keeps_single_definition_live_after_zero_trip() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoopLt {
                a: 4,
                b: 4,
                exit: 4,
            },
            Op::Add { dst: 2, a: 0, b: 5 },
            Op::LoopEnd { target: 1 },
            Op::StoreOutput { slot: 0, src: 2 },
        ],
        6,
        vec![(4, 0.0), (5, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32)];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(matches!(optimized.ops[2], Op::Add { dst: 2, .. }));
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
    assert_eq!(bits(b[0][0]), bits(Lane16::zero()));
}

#[test]
pub(super) fn licm_does_not_hoist_dynamically_indexed_registers() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 5 },
            Op::LoopLt {
                a: 1,
                b: 6,
                exit: 7,
            },
            Op::Add { dst: 2, a: 0, b: 6 },
            Op::LoadRegIndexed {
                dst: 3,
                base: 2,
                idx: 5,
                stride: 1,
                len: 1,
            },
            Op::MaskedAdd { dst: 1, a: 1, b: 6 },
            Op::LoopEnd { target: 2 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        7,
        vec![(5, 0.0), (6, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32)];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(matches!(optimized.ops[3], Op::Add { dst: 2, .. }));
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
}

#[test]
pub(super) fn licm_preserves_inactive_quad_transcendental_values() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoopPush { cond: 1, exit: 7 },
            Op::Sin { dst: 2, src: 0 },
            Op::Mov { dst: 3, src: 2 },
            Op::MaskedMov { dst: 1, src: 4 },
            Op::LoopEnd { target: 2 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        5,
        vec![(4, 0.0)],
        Vec::new(),
    );
    let inputs = vec![
        lanes(|i| i as f32 * 0.1),
        lanes(|i| if i < 4 { f32::from_bits(u32::MAX) } else { 0.0 }),
    ];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
}

#[test]
pub(super) fn licm_preserves_read_before_definition() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 4 },
            Op::Mov { dst: 3, src: 4 },
            Op::LoopLt {
                a: 1,
                b: 5,
                exit: 8,
            },
            Op::MaskedAdd { dst: 3, a: 3, b: 2 },
            Op::Add { dst: 2, a: 0, b: 6 },
            Op::MaskedAdd { dst: 1, a: 1, b: 6 },
            Op::LoopEnd { target: 3 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        7,
        vec![(4, 0.0), (5, 2.0), (6, 1.0)],
        Vec::new(),
    );
    let inputs = vec![lanes(|i| i as f32 * 0.25)];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(matches!(optimized.ops[5], Op::Add { dst: 2, .. }));
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
}

#[test]
pub(super) fn licm_preserves_masked_move_inactive_lanes() {
    let raw = frag(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoopPush { cond: 1, exit: 7 },
            Op::MaskedMov { dst: 2, src: 0 },
            Op::Mov { dst: 3, src: 2 },
            Op::MaskedMov { dst: 1, src: 4 },
            Op::LoopEnd { target: 2 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        5,
        vec![(4, 0.0)],
        Vec::new(),
    );
    let inputs = vec![
        lanes(|i| i as f32 + 1.0),
        lanes(|i| {
            if i == 0 {
                f32::from_bits(u32::MAX)
            } else {
                0.0
            }
        }),
    ];
    let original = raw.unoptimized();
    let mut optimized = original.clone();
    super::hoist_loop_invariants(&mut optimized);
    assert!(optimized
        .ops
        .iter()
        .any(|op| matches!(op, Op::MaskedMov { dst: 2, .. })));
    let (a, _) = run_fragment(&original, &[], &inputs, Lane16::all_ones());
    let (b, _) = run_fragment(&optimized, &[], &inputs, Lane16::all_ones());
    assert_eq!(bits(a[0][0]), bits(b[0][0]));
    assert_eq!(a[0][0].to_array()[0], 1.0);
    assert_eq!(a[0][0].to_array()[1], 0.0);
    let mut incorrect = original.clone();
    incorrect.ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mov { dst: 2, src: 0 },
        Op::LoopPush { cond: 1, exit: 7 },
        Op::Mov { dst: 3, src: 2 },
        Op::MaskedMov { dst: 1, src: 4 },
        Op::LoopEnd { target: 3 },
        Op::StoreOutput { slot: 0, src: 3 },
    ];
    let (wrong, _) = run_fragment(&incorrect, &[], &inputs, Lane16::all_ones());
    assert_ne!(bits(a[0][0]), bits(wrong[0][0]));
}

#[test]
pub(super) fn reduce_const_pow_replaces_integer_and_sqrt_exponents() {
    // Every cheap exact integer exponent, plus the `sqrt`/identity/zero special cases.
    for exp in [
        128.0f32, 64.0, 32.0, 16.0, 8.0, 5.0, 4.0, 2.0, 0.5, 1.0, 0.0,
    ] {
        let (raw, shader) = compile_frag(&pow_frag(exp));
        assert!(
            raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
            "pow({exp}) must start as a Pow: {:?}",
            raw.ops
        );
        assert!(
            !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
            "pow({exp}) kept a Pow: {:?}",
            shader.ops
        );
        let (out, alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());
        assert!(alive.all_true());
        let got = out[0][0].to_array();
        for (i, &value) in got.iter().enumerate() {
            let x = (i as f32 + 0.5) * 0.03125;
            let want = x.powf(exp);
            assert!(
                (value - want).abs() <= 1e-5,
                "pow({exp}) lane {i}: {value} vs {want}"
            );
        }
        let mut read = vec![false; shader.num_regs];
        for op in &shader.ops {
            op.mark_reads_into(&mut read, true);
        }
        let mut dead = Vec::new();
        let mut writes = Vec::new();
        for op in &shader.ops {
            writes.clear();
            op.collect_writes(&mut writes);
            for &r in &writes {
                if !read.get(r as usize).copied().unwrap_or(true) {
                    dead.push(r);
                }
            }
        }
        assert!(
            dead.is_empty(),
            "pow({exp}) left dead registers {dead:?}: {:?}",
            shader.ops
        );
    }
}

#[test]
pub(super) fn reduce_const_pow_keeps_non_integer_and_high_cost_exponents() {
    // `2.2` and `0.4545` are sRGB-ish fractional powers, `-1.25`/`-0.25` are neither
    // integers nor half-integers, and `200.5`/`200.0`/`255.0` sit outside the exact windows.
    for exp in [2.2f32, 0.4545, -1.25, -0.25, 200.5, 200.0, 255.0] {
        let (_, shader) = compile_frag(&pow_frag(exp));
        assert!(
            shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
            "pow({exp}) must stay a Pow: {:?}",
            shader.ops
        );
    }
}

#[test]
pub(super) fn reduce_const_pow_folds_schlick_fresnel() {
    // Three.js PBR writes the Schlick term as `pow(1.0 - ndv, 5.0)`, whose base is a temporary.
    let fs = r#"
            precision highp float;
            varying float v_ndv;
            void main() {
                float f = pow(1.0 - v_ndv, 5.0);
                gl_FragColor = vec4(f, 0.0, 0.0, 1.0);
            }
        "#;
    let (raw, shader) = compile_frag(fs);
    assert!(
        raw.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
        "{:?}",
        raw.ops
    );
    assert!(
        !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })),
        "{:?}",
        shader.ops
    );
    let inputs = vec![lanes(|i| (i as f32 + 0.5) / 16.0)];
    let (out, alive) = run_fragment(&shader, &[], &inputs, Lane16::all_ones());
    assert!(alive.all_true());
    let got = out[0][0].to_array();
    for (i, &value) in got.iter().enumerate() {
        let ndv = (i as f32 + 0.5) / 16.0;
        let want = (1.0 - ndv).powf(5.0);
        assert!((value - want).abs() <= 1e-6, "lane {i}: {value} vs {want}");
    }
}

#[test]
pub(super) fn reduce_const_pow_chain_never_clobbers_its_operand() {
    // `x = pow(x, n)` writes the operand register: only the last `Mul` may name it.
    for n in [2.0f32, 3.0, 5.0, 32.0, 127.0, 128.0] {
        let mut next = 4usize;
        let chain = super::pow_chain(n, 3, 3, &mut next).expect("a cheap integer exponent");
        assert_eq!(
            chain.len(),
            super::pow_mul_count(n as u32) as usize,
            "{chain:?}"
        );
        for (k, op) in chain.iter().enumerate() {
            let Op::Mul { dst, a, .. } = *op else {
                panic!("not a Mul: {op:?}")
            };
            assert!(
                k + 1 == chain.len() || dst != 3,
                "pow({n}) clobbered x early: {chain:?}"
            );
            assert!(
                a != 3 || dst != 3 || k + 1 == chain.len(),
                "pow({n}) read x late: {chain:?}"
            );
        }
    }
}

#[test]
pub(super) fn reduce_const_pow_negative_chain_reciprocates_without_clobbering() {
    // `pow(x, -n)` is `1 / x` into a fresh register, then the positive chain into `dst`.
    let mut next = 4usize;
    let single = super::pow_neg_chain(1, 3, 3, 9, &mut next).expect("a cheap exponent");
    assert_eq!(single, vec![Op::Div { dst: 3, a: 9, b: 3 }], "pow(x, -1)");
    assert_eq!(next, 4, "pow(x, -1) allocated a register");
    for n in [2u32, 3, 5, 32, 127, 128] {
        let mut next = 4usize;
        let chain = super::pow_neg_chain(n, 3, 3, 9, &mut next).expect("a cheap exponent");
        let muls = super::pow_mul_count(n) as usize;
        assert_eq!(chain.len(), muls + 1, "pow(x, -{n}): {chain:?}");
        assert_eq!(next, 4 + muls, "pow(x, -{n}): {chain:?}");
        assert_eq!(
            chain[0],
            Op::Div { dst: 4, a: 9, b: 3 },
            "pow(x, -{n}): {chain:?}"
        );
        let (last, head) = chain.split_last().expect("a chain");
        for op in &head[1..] {
            assert!(matches!(op, Op::Mul { .. }), "not a Mul: {op:?}");
            assert!(
                !super::op_writes_reg(op, 3),
                "pow(x, -{n}) clobbered x: {chain:?}"
            );
        }
        assert!(
            super::op_writes_reg(last, 3),
            "pow(x, -{n}) missed dst: {chain:?}"
        );
    }
}

/// Monotone integer key: adjacent floats differ by one and `-0.0`/`+0.0` coincide.
pub(super) fn float_key(v: f32) -> i64 {
    let bits = i64::from(v.to_bits() as i32);
    if bits < 0 {
        i64::MIN - bits
    } else {
        bits
    }
}

pub(super) fn assert_within_ulps(got: f32, want: f32, ulps: u64, what: &str) {
    if got.to_bits() == want.to_bits() {
        return;
    }
    assert!(
        got.is_finite() && want.is_finite(),
        "{what}: {got} vs {want}"
    );
    let distance = float_key(got).abs_diff(float_key(want));
    assert!(
        distance <= ulps,
        "{what}: {got} vs {want} is {distance} ULP apart"
    );
}

#[test]
pub(super) fn reduce_const_pow_folds_one_over_sqrt_of_a_pow_into_rsqrt() {
    // `pow(x, 0.5)` lowers to `Sqrt`, so the `1.0 / ...` around it must fuse into one `Rsqrt`.
    for body in ["1.0 / sqrt(x)", "1.0 / pow(x, 0.5)"] {
        let source = format!(
            "precision highp float; uniform float x; void main() {{ \
             gl_FragColor = vec4({body}, 0.0, 0.0, 1.0); }}"
        );
        let (_, shader) = compile_frag(&source);
        let all: Vec<Op> = shader
            .setup_ops
            .iter()
            .chain(&shader.ops)
            .copied()
            .collect();
        assert!(
            !all.iter()
                .any(|op| matches!(op, Op::Div { .. } | Op::Sqrt { .. } | Op::Pow { .. })),
            "{body}: {all:?}"
        );
        let rsqrt = all
            .iter()
            .filter(|op| matches!(op, Op::Rsqrt { .. }))
            .count();
        assert_eq!(rsqrt, 1, "{body}: {all:?}");
        for x in [0.0f32, 0.25, 2.0, 100.0] {
            let (out, _) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
            let got = out[0][0].to_array()[0];
            assert_within_ulps(got, 1.0 / x.sqrt(), 2, &format!("{body} at {x}"));
        }
    }
}

#[test]
pub(super) fn reduce_const_pow_integer_chains_match_powf_within_ulps() {
    // `x` is a uniform, so only the exponent is a draw constant and every lane is exercised.
    let values = [
        0.0f32, 1e-6, 0.0625, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 7.25, 100.0,
    ];
    // Squaring doubles the relative error, so `-128`'s eight squarings compound to 66 ULP
    // (measured); the exponents shaders use stay within 2, and `127`'s twelve `Mul`s within 4.
    let cases = [
        (-1.0f32, 2u64),
        (-2.0, 2),
        (-3.0, 2),
        (-0.5, 2),
        (-128.0, 128),
        (1.5, 2),
        (2.5, 2),
        (32.0, 2),
        (64.0, 2),
        (127.0, 8),
        (128.0, 2),
    ];
    for (exp, ulps) in cases {
        let source = format!(
            "precision highp float; uniform float x; void main() {{ \
             gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
        );
        let (_, shader) = compile_frag(&source);
        assert!(
            !shader
                .ops
                .iter()
                .chain(&shader.setup_ops)
                .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
            "pow({exp}) kept a transcendental: {:?}",
            shader.ops
        );
        for &x in &values {
            let (out, alive) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
            assert!(alive.all_true());
            let got = out[0][0].to_array();
            let want = x.powf(exp);
            for (lane, value) in got.iter().enumerate() {
                assert_within_ulps(*value, want, ulps, &format!("pow({x}, {exp}) lane {lane}"));
            }
        }
    }
}

/// `pow(x, ±(n + 0.5))` is `x^n * sqrt(x)`, and reciprocating first keeps the negative
/// forms inside the `f32` range; `14.5` is Aquarium's `fogPower`.
#[test]
pub(super) fn reduce_const_pow_lowers_every_half_integer_exponent() {
    let values = [
        0.0f32, 1e-6, 0.0625, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 7.25, 100.0,
    ];
    // Squaring doubles the relative error, so `±63.5`'s six squarings stay inside 64 ULP
    // (measured 35); `14.5` is 1 ULP, tighter than `exp2(14.5 * log2(x))` managed.
    let cases = [
        (-63.5f32, 64u64),
        (-3.5, 4),
        (1.5, 2),
        (2.5, 2),
        (14.5, 2),
        (63.5, 2),
        (127.5, 4),
    ];
    for (exp, ulps) in cases {
        let source = format!(
            "precision highp float; uniform float x; void main() {{ \
             gl_FragColor = vec4(pow(x, {exp:?}), 0.0, 0.0, 1.0); }}"
        );
        let (_, shader) = compile_frag(&source);
        let all: Vec<Op> = shader
            .setup_ops
            .iter()
            .chain(&shader.ops)
            .copied()
            .collect();
        assert!(
            !all.iter()
                .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
            "pow({exp}) kept a transcendental: {all:?}"
        );
        let roots = |want: fn(&Op) -> bool| all.iter().filter(|op| want(op)).count();
        if exp > 0.0 {
            assert_eq!(
                roots(|op| matches!(op, Op::Sqrt { .. })),
                1,
                "pow({exp}): {all:?}"
            );
        } else {
            assert_eq!(
                roots(|op| matches!(op, Op::Rsqrt { .. })),
                1,
                "pow({exp}): {all:?}"
            );
        }
        for &x in &values {
            let (out, alive) = run_fragment(&shader, &[x], &[], Lane16::all_ones());
            assert!(alive.all_true());
            let want = x.powf(exp);
            for (lane, value) in out[0][0].to_array().iter().enumerate() {
                assert_within_ulps(*value, want, ulps, &format!("pow({x}, {exp}) lane {lane}"));
            }
        }
    }
    for (exp, n) in [(14.5f32, 14u32), (127.5, 127), (-3.5, 3), (-63.5, 63)] {
        assert_eq!(
            super::half_pow_magnitude(exp),
            Some((n, exp < 0.0)),
            "pow({exp})"
        );
    }
    for exp in [
        0.5f32,
        -0.5,
        0.25,
        2.0,
        -3.0,
        14.3,
        200.5,
        f32::INFINITY,
        f32::NAN,
    ] {
        assert_eq!(super::half_pow_magnitude(exp), None, "pow({exp})");
    }
}

#[test]
pub(super) fn reduce_const_pow_negative_half_integer_reciprocates_before_the_chain() {
    // `pow(1e3, -14.5)` is ~3e-44; `x^n` first would overflow to `inf` and lose it.
    let mut next = 4usize;
    let (chain, created) =
        super::pow_half_chain(14, true, 3, 3, None, &mut next).expect("a cheap exponent");
    assert_eq!(created, Some(4), "materialized 1.0: {chain:?}");
    assert_eq!(chain[0], Op::Div { dst: 5, a: 4, b: 3 }, "{chain:?}");
    assert_eq!(
        chain[chain.len() - 1],
        Op::Mul {
            dst: 3,
            a: 6,
            b: 11
        },
        "{chain:?}"
    );
    assert_eq!(next, 12, "{chain:?}");
    let mut cached = 4usize;
    let (_, created) =
        super::pow_half_chain(2, true, 3, 3, Some(9), &mut cached).expect("a cheap exponent");
    assert_eq!(created, None, "a cached 1.0 is reused");
}

pub(super) const AQUARIUM_LIT_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_normal;
uniform vec3 u_light;
uniform vec3 u_eye;
uniform float u_shininess;
uniform float u_fogPower;
uniform float u_useFog;
uniform float u_fog;
out vec4 fragColor;
void main(){
  vec3 h = normalize(normalize(u_light) + normalize(u_eye));
  float spec = pow(max(0.0, dot(v_normal, h)), u_shininess);
  vec3 color = vec3(spec);
  if (u_useFog > 0.5) { color *= pow(u_fog, u_fogPower); }
  fragColor = vec4(color, 1.0);
}
"#;

#[test]
pub(super) fn constant_pow_exponents_specialize_and_lower_to_mul_chains() {
    let raw =
        crate::shader::glsl::compile_stage(AQUARIUM_LIT_FS, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("the lit fragment compiles");
    let slot = |name: &str| {
        u32::from(
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .expect(name)
                .offset,
        )
    };
    let (use_fog, shininess, fog_power) =
        (slot("u_useFog"), slot("u_shininess"), slot("u_fogPower"));
    let slots = super::branch_uniform_slots(&raw);
    assert_eq!(
        slots.first(),
        Some(&use_fog),
        "the `if` gate comes first: {slots:?}"
    );
    assert!(
        slots.contains(&shininess),
        "u_shininess is an exponent: {slots:?}"
    );
    assert!(
        slots.contains(&fog_power),
        "u_fogPower is an exponent: {slots:?}"
    );

    let pows = |shader: &CompiledShader| {
        shader
            .ops
            .iter()
            .chain(&shader.setup_ops)
            .filter(|op| matches!(op, Op::Pow { .. }))
            .count()
    };
    let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
    assert_eq!(pows(&plain), 2, "{:?}", plain.ops);
    let lit = super::specialize_uniforms(&raw, &[(shininess, 50.0), (fog_power, 14.5)])
        .expect("specialized");
    assert_eq!(pows(&lit), 0, "both exponents lowered: {:?}", lit.ops);
    // Negative control: `14.3` is neither an integer nor a half-integer, so it stays `Pow`.
    let odd = super::specialize_uniforms(&raw, &[(shininess, 14.3), (fog_power, 14.5)])
        .expect("specialized");
    assert_eq!(
        pows(&odd),
        1,
        "a non-half-integer exponent keeps its Pow: {:?}",
        odd.ops
    );

    let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    let (light, eye, fog) = (
        slot("u_light") as usize,
        slot("u_eye") as usize,
        slot("u_fog") as usize,
    );
    uniforms[light..light + 3].copy_from_slice(&[0.5, 0.75, 0.25]);
    uniforms[eye..eye + 3].copy_from_slice(&[0.0, 0.0, 1.0]);
    uniforms[use_fog as usize] = 1.0;
    uniforms[shininess as usize] = 50.0;
    uniforms[fog_power as usize] = 14.5;
    uniforms[fog] = 0.9;
    let inputs = vec![lanes(|i| (i as f32 + 0.5) / 16.0)];
    let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
    let (got, got_alive) = run_fragment(&lit, &uniforms, &inputs, Lane16::all_ones());
    assert_eq!(bits(want_alive), bits(got_alive));
    let mut worst = 0.0f32;
    for channel in 0..4 {
        let (a, b) = (want[0][channel].to_array(), got[0][channel].to_array());
        for i in 0..16 {
            worst = worst.max((a[i] - b[i]).abs());
        }
    }
    assert!(worst <= 1e-5, "specialized output differs by {worst}");
}

/// Aquarium's live `diffuse_fog` fragment stage (71 of its 132 draws), verbatim except for
/// the ES3 spellings. `ambient`/`specular`/`lightColor` are per-material colors.
pub(super) const AQUARIUM_DIFFUSE_FOG_FS: &str = r#"#version 300 es
precision highp float;
uniform vec4 lightColor;
in vec4 v_position;
in vec2 v_texCoord;
in vec3 v_normal;
in vec3 v_surfaceToLight;
in vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
uniform float fogPower;
uniform float fogMult;
uniform float fogOffset;
uniform vec4 fogColor;
out vec4 fragColor;
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  outColor = mix(outColor, vec4(fogColor.rgb, diffuseColor.a),
   clamp(pow((v_position.z / v_position.w), fogPower) * fogMult - fogOffset,0.0,1.0));
  fragColor = outColor;
}
"#;

#[test]
pub(super) fn aquarium_diffuse_fog_specializes_without_crowding_the_cache() {
    let raw = crate::shader::glsl::compile_stage(
        AQUARIUM_DIFFUSE_FOG_FS,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    )
    .expect("the Aquarium diffuse_fog fragment compiles");
    let slot = |name: &str| {
        u32::from(
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .expect(name)
                .offset,
        )
    };
    let (shininess, fog_power) = (slot("shininess"), slot("fogPower"));
    let slots = super::branch_uniform_slots(&raw);
    assert_eq!(
        slots,
        [shininess, fog_power],
        "only the two exponents: {slots:?}"
    );
    // The per-material `vec4` colors must not key the four-entry specialization cache.
    for name in ["ambient", "specular", "lightColor", "fogColor"] {
        let base = slot(name);
        assert!(
            (base..base + 4).all(|s| !slots.contains(&s)),
            "{name} is a color and must not gate: {slots:?}"
        );
    }
    for &s in &slots {
        let owner = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| s >= u32::from(u.offset) && s < u32::from(u.offset) + u.array_len.max(1));
        assert!(
            owner.is_none_or(|u| u.ty.scalar_count() == 1),
            "slot {s} belongs to a vector uniform: {slots:?}"
        );
    }

    let lit = super::specialize_uniforms(&raw, &[(shininess, 50.0), (fog_power, 14.5)])
        .expect("specialized");
    let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
    let pows = |shader: &CompiledShader| {
        shader
            .setup_ops
            .iter()
            .chain(&shader.ops)
            .filter(|op| matches!(op, Op::Pow { .. }))
            .count()
    };
    assert_eq!(
        pows(&plain),
        2,
        "both live exponents stay Pow before specialization"
    );
    assert_eq!(pows(&lit), 0, "both constant exponents lower");
    let all: Vec<Op> = lit.setup_ops.iter().chain(&lit.ops).copied().collect();
    assert!(
        !all.iter()
            .any(|op| matches!(op, Op::Pow { .. } | Op::Log2 { .. } | Op::Exp2 { .. })),
        "both constant exponents lower to exact chains: {all:?}"
    );
}

/// A scalar `Mul` gate is still worth specializing; a per-material `vec4` color is not.
pub(super) const SCALAR_VS_COLOR_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_normal;
uniform vec4 u_color;
uniform float u_weight;
uniform float u_useFog;
out vec4 fragColor;
void main(){
  vec3 n = normalize(v_normal);
  float l = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);
  vec4 c = u_color * (l * u_weight);
  if (u_useFog > 0.5) { c *= 0.5; }
  fragColor = c;
}
"#;

#[test]
pub(super) fn branch_slots_keep_a_scalar_mul_gate_and_drop_a_color() {
    let raw = crate::shader::glsl::compile_stage(
        SCALAR_VS_COLOR_FS,
        ShaderStage::Fragment,
        GlApi::WebGl2,
    )
    .expect("the gated color fragment compiles");
    let slot = |name: &str| {
        u32::from(
            raw.reflection
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .expect(name)
                .offset,
        )
    };
    let (use_fog, weight, color) = (slot("u_useFog"), slot("u_weight"), slot("u_color"));
    let slots = super::branch_uniform_slots(&raw);
    assert_eq!(
        slots,
        [use_fog, weight],
        "the scalar gate stays, the color goes: {slots:?}"
    );
    assert!(
        (color..color + 4).all(|s| !slots.contains(&s)),
        "u_color is not a key"
    );
}

pub(super) const CLIP_VS: &str = r#"
        attribute vec4 a_plane;
        attribute vec3 a_pos;
        varying vec4 v_plane;
        varying vec3 v_pos;
        void main() {
            v_plane = a_plane;
            v_pos = a_pos;
            gl_Position = vec4(a_pos.xy, 0.0, 1.0);
        }
    "#;

pub(super) const CLIP_FS: &str = r#"
        precision highp float;
        varying vec4 v_plane;
        varying vec3 v_pos;
        vec3 clipPlane(vec4 plane, vec3 p) {
            if (plane.x > 100.0) return p;
            if (dot(plane.xyz, p) + plane.w < 0.0) return p;
            return max(p, vec3(0.5));
        }
        void main() {
            vec3 p = clipPlane(v_plane, v_pos);
            gl_FragColor = vec4(p, 1.0);
        }
    "#;

#[test]
pub(super) fn if_convert_exit_tail_depth0_and_depth1_parity() {
    let api = crate::shader::ir::GlApi::WebGl1;
    let linked = crate::shader::link::link_raw(
        crate::shader::glsl::compile_stage(CLIP_VS, ShaderStage::Vertex, api).expect("vs"),
        crate::shader::glsl::compile_stage(CLIP_FS, ShaderStage::Fragment, api).expect("fs"),
        &[],
    )
    .expect("links");
    // Lanes 0..3 take the outer early return, then lanes cycle through `p.z = -1, 0, 1` so the
    // tail's then arm and its fall-through arm both stay live at mask depth 1.
    let plane = |i: usize| [if i < 4 { 200.0 } else { 0.0 }, 0.0, 1.0, 0.5];
    let inputs: Vec<Lane16> = (0..7)
        .map(|slot: usize| {
            lanes(move |i| match slot {
                0..=3 => plane(i)[slot],
                _ => (i as i32 % 3) as f32 - 1.0,
            })
        })
        .collect();
    let optimized = differential(linked.fs, &[], &inputs, Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::EndIfExit { .. })),
        "the inlined exit tail must fold away: {:?}",
        optimized.ops
    );
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::IfCmp { .. })),
        "the tail comparison must fold into a `Select`: {:?}",
        optimized.ops
    );

    // The same tail at depth 0, where only the flag's constant `1.0` seed proves the arm split.
    // `with_prologue` prepends five ops, so the skip targets are absolute.
    let mut body = vec![
        Op::Mov { dst: 10, src: 5 },
        Op::Mov { dst: 20, src: 7 },
        Op::Mov { dst: 21, src: 7 },
        Op::Mov { dst: 22, src: 7 },
        Op::Mov { dst: 23, src: 7 },
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 0,
            b: 6,
            skip: 15,
        },
        Op::Max {
            dst: 30,
            a: 0,
            b: 8,
        },
        Op::MaskedMov { dst: 20, src: 30 },
        Op::MaskedMov { dst: 21, src: 30 },
        Op::MaskedMov { dst: 10, src: 7 },
        Op::EndIfExit { flag: 10, skip: 19 },
        Op::Min {
            dst: 30,
            a: 0,
            b: 9,
        },
        Op::MaskedMov { dst: 20, src: 30 },
        Op::MaskedMov { dst: 21, src: 30 },
        Op::MaskPop,
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        32,
        vec![(5, 1.0), (6, 8.0), (7, 0.0), (8, 2.0), (9, 0.5)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::EndIfExit { .. })),
        "the depth-0 exit tail must fold away: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Select { .. })),
        "the depth-0 tail should merge through a `Select`: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn if_convert_exit_tail_refuses_discard_and_interior_jump() {
    let mut consts = super::RegMap::new(8);
    consts.insert(5, 1.0f32.to_bits());
    consts.insert(7, 0.0f32.to_bits());
    let tail = |body: Vec<Op>| -> Vec<Op> {
        let mut next = super::max_reg(&body);
        super::if_convert_exit_tails(&body, &mut next, &consts).unwrap_or(body)
    };
    // A `discard` retires lanes, so the arm cannot become a lane-wise `Select`.
    let discard = vec![
        Op::Mov { dst: 10, src: 5 },
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 0,
            b: 6,
            skip: 3,
        },
        Op::Discard,
        Op::EndIfExit { flag: 10, skip: 5 },
        Op::Max {
            dst: 30,
            a: 0,
            b: 8,
        },
        Op::MaskPop,
    ];
    assert_eq!(
        tail(discard.clone()),
        discard,
        "a discard must keep the exit tail masked"
    );
    // An entry into the middle of an arm would skip the arm's other half.
    let entered = vec![
        Op::Mov { dst: 10, src: 5 },
        Op::Jump { target: 3 },
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 0,
            b: 6,
            skip: 4,
        },
        Op::Max {
            dst: 30,
            a: 0,
            b: 8,
        },
        Op::EndIfExit { flag: 10, skip: 6 },
        Op::Min {
            dst: 30,
            a: 0,
            b: 9,
        },
        Op::MaskPop,
    ];
    assert_eq!(
        tail(entered.clone()),
        entered,
        "an interior jump target must keep the tail masked"
    );
}

#[test]
pub(super) fn if_convert_exit_tail_merges_a_live_flag_and_drops_a_dead_one() {
    let mut consts = super::RegMap::new(8);
    consts.insert(5, 1.0f32.to_bits());
    consts.insert(7, 0.0f32.to_bits());
    let tail = |after: Vec<Op>| -> Vec<Op> {
        let mut body = vec![
            Op::Mov { dst: 10, src: 5 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 6,
                skip: 3,
            },
            Op::MaskedMov { dst: 20, src: 2 },
            Op::EndIfExit { flag: 10, skip: 5 },
            Op::MaskedMov { dst: 20, src: 3 },
            Op::MaskPop,
        ];
        body.extend(after);
        let mut next = super::max_reg(&body);
        super::if_convert_exit_tails(&body, &mut next, &consts).unwrap_or(body)
    };
    let merges_flag = |ops: &[Op]| {
        ops.iter().any(|op| {
            matches!(
                op,
                Op::MaskedClearIf { dst: 10, .. } | Op::MaskedMov { dst: 10, .. }
            )
        })
    };
    // `MaskPop` reads nothing, so a flag nothing else reads needs no merge.
    let dead = tail(vec![Op::StoreOutput { slot: 0, src: 20 }]);
    assert!(
        !merges_flag(&dead),
        "a dead flag must not be merged: {dead:?}"
    );
    // The same tail with a later flag read keeps the merge.
    let live = tail(vec![
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 10 },
    ]);
    assert!(merges_flag(&live), "a live flag must merge: {live:?}");
}

/// Runs the constant fold and constant-branch fold over a bare shader.
pub(super) fn folded_shader(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> CompiledShader {
    let mut shader = compiled(ops, 40, consts);
    super::fold_constants(&mut shader, &mut super::Scratch::default());
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    shader
}

pub(super) fn folded(ops: Vec<Op>, consts: Vec<(u16, f32)>) -> Vec<Op> {
    folded_shader(ops, consts).ops
}

#[test]
pub(super) fn folds_constant_comparisons_into_masks() {
    let ops = vec![
        Op::Lt {
            dst: 10,
            a: 5,
            b: 6,
        },
        Op::Gt {
            dst: 11,
            a: 5,
            b: 6,
        },
        Op::Eq {
            dst: 12,
            a: 5,
            b: 5,
        },
        Op::Ne {
            dst: 13,
            a: 5,
            b: 5,
        },
        Op::And {
            dst: 14,
            a: 10,
            b: 11,
        },
        Op::Or {
            dst: 15,
            a: 10,
            b: 11,
        },
        Op::Not { dst: 16, src: 10 },
    ];
    let shader = folded_shader(ops, vec![(5, 1.0), (6, 2.0)]);
    let bits_of = |r: u16| {
        shader.ops.iter().find_map(|op| match *op {
            Op::Mov { dst, src } if dst == r => shader
                .const_inits
                .iter()
                .find(|&&(cr, _)| cr == src)
                .map(|&(_, v)| v.to_bits()),
            _ => None,
        })
    };
    assert_eq!(bits_of(10), Some(u32::MAX), "1 < 2 is true");
    assert_eq!(bits_of(11), Some(0), "1 > 2 is false");
    assert_eq!(bits_of(12), Some(u32::MAX), "1 == 1 is true");
    assert_eq!(bits_of(13), Some(0), "1 != 1 is false");
    assert_eq!(bits_of(14), Some(0), "true & false is false");
    assert_eq!(bits_of(15), Some(u32::MAX), "true | false is true");
    assert_eq!(bits_of(16), Some(0), "!true is false");
}

#[test]
pub(super) fn folds_constant_true_and_false_mask_branches() {
    // if (1 < 2) { r20 = c } else { r21 = c }
    let true_else = vec![
        Op::Lt {
            dst: 10,
            a: 5,
            b: 6,
        },
        Op::MaskPush { cond: 10, skip: 3 },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskElse { skip: 5 },
        Op::MaskedMov { dst: 21, src: 7 },
        Op::MaskPop,
    ];
    let out = folded(true_else, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
    assert!(
        !out.iter()
            .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop)),
        "the taken branch must unfold: {out:?}"
    );
    assert!(
        out.iter()
            .any(|op| matches!(op, Op::Mov { dst: 20, src: 7 })),
        "the taken arm must survive unmasked: {out:?}"
    );
    assert!(
        !out.iter().any(|op| matches!(op, Op::Mov { dst: 21, .. })),
        "the else arm must drop: {out:?}"
    );

    // if (1 > 2) { r20 = c } else { r21 = c }
    let false_else = vec![
        Op::Gt {
            dst: 10,
            a: 5,
            b: 6,
        },
        Op::MaskPush { cond: 10, skip: 3 },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskElse { skip: 5 },
        Op::MaskedMov { dst: 21, src: 7 },
        Op::MaskPop,
    ];
    let out = folded(false_else, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
    assert!(
        !out.iter()
            .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop)),
        "the skipped branch must unfold: {out:?}"
    );
    assert!(
        out.iter()
            .any(|op| matches!(op, Op::Mov { dst: 21, src: 7 })),
        "the else arm must become the taken arm: {out:?}"
    );
    assert!(
        !out.iter().any(|op| matches!(op, Op::Mov { dst: 20, .. })),
        "the then arm must drop: {out:?}"
    );
}

#[test]
pub(super) fn folds_constant_ifcmp_and_drops_a_skipped_body() {
    // A fused `if (1 < 2) r20 = c;` with no else.
    let taken = vec![
        Op::IfCmp {
            op: CmpOp::Lt,
            a: 5,
            b: 6,
            skip: 2,
        },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskPop,
    ];
    let out = folded(taken, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
    assert!(
        !out.iter()
            .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPop)),
        "{out:?}"
    );
    assert!(
        out.iter()
            .any(|op| matches!(op, Op::Mov { dst: 20, src: 7 })),
        "{out:?}"
    );

    // A fused `if (1 > 2) r20 = c;` with no else: the body and pop both go.
    let skipped = vec![
        Op::IfCmp {
            op: CmpOp::Gt,
            a: 5,
            b: 6,
            skip: 2,
        },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskPop,
    ];
    let out = folded(skipped, vec![(5, 1.0), (6, 2.0), (7, 0.5)]);
    assert!(
        !out.iter()
            .any(|op| matches!(op, Op::IfCmp { .. } | Op::MaskPop)),
        "{out:?}"
    );
    assert!(
        !out.iter().any(|op| matches!(op, Op::Mov { dst: 20, .. })),
        "{out:?}"
    );
}

#[test]
pub(super) fn refuses_to_fold_a_mask_condition_a_loop_mutates() {
    let all_ones = f32::from_bits(u32::MAX);
    // `r5` is a const init but the loop body overwrites it, so its value at the push is
    // loop-carried and must not be folded.
    let mutated = vec![
        Op::LoopPush { cond: 9, exit: 6 },
        Op::MaskPush { cond: 5, skip: 3 },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskPop,
        Op::Add { dst: 5, a: 1, b: 6 },
        Op::LoopEnd { target: 0 },
    ];
    let out = folded(
        mutated,
        vec![(5, all_ones), (6, 2.0), (7, 0.5), (9, all_ones)],
    );
    assert!(
        out.iter()
            .any(|op| matches!(op, Op::MaskPush { cond: 5, .. })),
        "a loop-mutated condition must stay a branch: {out:?}"
    );

    // The same push with an untouched constant condition folds.
    let immutable = vec![
        Op::LoopPush { cond: 9, exit: 6 },
        Op::MaskPush { cond: 5, skip: 3 },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskPop,
        Op::Add { dst: 8, a: 1, b: 6 },
        Op::LoopEnd { target: 0 },
    ];
    let out = folded(
        immutable,
        vec![(5, all_ones), (6, 2.0), (7, 0.5), (9, all_ones)],
    );
    assert!(
        !out.iter().any(|op| matches!(op, Op::MaskPush { .. })),
        "an immutable condition inside a loop must fold: {out:?}"
    );
}

#[test]
pub(super) fn constant_branches_match_the_unoptimized_shader() {
    // `with_prologue` prepends five ops, so the skip targets are absolute.
    let mut body = vec![
        Op::Lt {
            dst: 10,
            a: 5,
            b: 6,
        },
        Op::MaskPush { cond: 10, skip: 8 },
        Op::MaskedMov { dst: 20, src: 7 },
        Op::MaskElse { skip: 10 },
        Op::MaskedMov { dst: 21, src: 7 },
        Op::MaskPop,
        Op::Gt {
            dst: 11,
            a: 5,
            b: 6,
        },
        Op::MaskPush { cond: 11, skip: 14 },
        Op::MaskedMov { dst: 22, src: 7 },
        Op::MaskElse { skip: 16 },
        Op::MaskedMov { dst: 23, src: 7 },
        Op::MaskPop,
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 2.0), (7, 0.5)],
        Vec::new(),
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), None);
}

#[test]
pub(super) fn folds_a_constant_vec_select_to_a_vec_move() {
    let select = |cond: u16| {
        vec![Op::VecSelect {
            count: 2,
            dst: 20,
            cond,
            t: 10,
            f: 12,
        }]
    };
    // `cond = 0` takes the false arm.
    let out = folded(select(8), vec![(8, 0.0), (10, 1.0), (12, 2.0)]);
    assert!(
        out.iter().any(|op| matches!(
            op,
            Op::VecMov {
                count: 2,
                dst: 20,
                src: 12
            }
        )),
        "a zero condition must pick the false arm: {out:?}"
    );
    // `cond = u32::MAX` takes the true arm.
    let out = folded(
        select(9),
        vec![(9, f32::from_bits(u32::MAX)), (10, 1.0), (12, 2.0)],
    );
    assert!(
        out.iter().any(|op| matches!(
            op,
            Op::VecMov {
                count: 2,
                dst: 20,
                src: 10
            }
        )),
        "an all-ones condition must pick the true arm: {out:?}"
    );
}

#[test]
pub(super) fn reduces_a_division_by_a_setup_computed_value() {
    let mut shader = compiled(
        vec![Op::Div {
            dst: 10,
            a: 1,
            b: 8,
        }],
        20,
        Vec::new(),
    );
    shader.setup_ops = vec![Op::Mul { dst: 8, a: 5, b: 6 }];
    shader.uniform_inits = vec![(5, 0), (6, 1)];
    super::pipeline::reduce_uniform_divs(&mut shader);
    assert!(
        shader.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
        "the per-fragment division must become a multiply: {:?}",
        shader.ops
    );
    assert!(
        shader
            .setup_ops
            .iter()
            .any(|op| matches!(op, Op::Div { b: 8, .. })),
        "the reciprocal must be computed in setup: {:?}",
        shader.setup_ops
    );
    assert!(
        shader.const_inits.iter().any(|&(_, v)| v == 1.0),
        "{:?}",
        shader.const_inits
    );

    // A setup value the body overwrites is not draw-invariant.
    let mut shader = compiled(
        vec![
            Op::Div {
                dst: 10,
                a: 1,
                b: 8,
            },
            Op::Add { dst: 8, a: 1, b: 5 },
        ],
        20,
        Vec::new(),
    );
    shader.setup_ops = vec![Op::Mul { dst: 8, a: 5, b: 6 }];
    shader.uniform_inits = vec![(5, 0), (6, 1)];
    super::pipeline::reduce_uniform_divs(&mut shader);
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::Div { b: 8, .. })),
        "a body-written divisor must keep its division: {:?}",
        shader.ops
    );
}

#[test]
pub(super) fn division_by_a_setup_value_matches_the_unoptimized_shader() {
    // d = u0 * u1 is hoisted; out = v0 / d.
    let mut body = vec![
        Op::Mul { dst: 8, a: 5, b: 6 },
        Op::Div {
            dst: 10,
            a: 1,
            b: 8,
        },
        Op::Mov { dst: 11, src: 7 },
        Op::Mov { dst: 12, src: 7 },
        Op::Mov { dst: 13, src: 7 },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        14,
        vec![(7, 0.0)],
        vec![(5, 0), (6, 1)],
    );
    let optimized = differential(
        raw,
        &[2.0, 3.0],
        &varyings(),
        Lane16::all_ones(),
        Some(1e-6),
    );
    assert!(
        optimized.ops.iter().all(|op| !matches!(op, Op::Div { .. })),
        "the per-fragment division should be gone: {:?}",
        optimized.ops
    );
    assert!(
        optimized
            .setup_ops
            .iter()
            .any(|op| matches!(op, Op::Div { .. })),
        "the reciprocal should be computed in setup_ops: {:?}",
        optimized.setup_ops
    );
}

pub(super) fn clustered(ops: Vec<Op>) -> Vec<Op> {
    super::vectorize_runs(&super::cluster_for_vectorization(&ops))
}

#[test]
pub(super) fn clusters_interleaved_scalar_ops_for_vectorization() {
    let adds = |dst: u16, a: u16, b: u16| Op::Add { dst, a, b };
    let muls = |dst: u16, a: u16, b: u16| Op::Mul { dst, a, b };
    let packed = clustered(vec![
        adds(10, 1, 2),
        muls(20, 5, 6),
        adds(11, 2, 3),
        muls(21, 7, 8),
        adds(12, 3, 4),
    ]);
    assert!(
        packed.iter().any(|op| matches!(
            op,
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                dst: 10,
                a: 1,
                b: 2
            }
        )),
        "the interleaved adds should coalesce: {packed:?}"
    );

    // RAW: the middle op writes r2, which the second add reads.
    let raw = vec![adds(10, 1, 2), muls(2, 5, 6), adds(11, 2, 3)];
    assert_eq!(
        clustered(raw.clone()),
        raw,
        "a RAW conflict must block the reorder"
    );
    // WAR: the middle op reads r11, which the second add writes.
    let war = vec![adds(10, 1, 2), muls(20, 11, 6), adds(11, 2, 3)];
    assert_eq!(
        clustered(war.clone()),
        war,
        "a WAR conflict must block the reorder"
    );
    // WAW: the middle op writes r11, the second add's destination.
    let waw = vec![adds(10, 1, 2), muls(11, 5, 6), adds(11, 2, 3)];
    assert_eq!(
        clustered(waw.clone()),
        waw,
        "a WAW conflict must block the reorder"
    );
}

#[test]
pub(super) fn interleaved_clustering_matches_the_unoptimized_shader() {
    let mut body = vec![
        Op::Add {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::Mul {
            dst: 20,
            a: 2,
            b: 6,
        },
        Op::Add {
            dst: 11,
            a: 2,
            b: 6,
        },
        Op::Mul {
            dst: 21,
            a: 3,
            b: 7,
        },
        Op::Add {
            dst: 12,
            a: 3,
            b: 7,
        },
        Op::Mov { dst: 13, src: 7 },
        Op::StoreOutput { slot: 4, src: 20 },
        Op::StoreOutput { slot: 5, src: 21 },
    ];
    body.extend(stores(10));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 1.0), (6, 2.0), (7, 3.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBin {
                op: VecBinOp::Add,
                count: 3,
                ..
            }
        )),
        "the interleaved adds should coalesce: {:?}",
        optimized.ops
    );
}

/// Many draw constants all read by the body: allocation pins one register per constant, so
/// the shader overflows the 256-register fast path. Constants start above the prologue's
/// registers so no load aliases them.
pub(super) fn overflow_body(count: u16) -> (Vec<Op>, Vec<(u16, f32)>) {
    let base = 20u16;
    let acc = base + count;
    let mut body = vec![Op::LoadInput {
        dst: acc + 2,
        slot: 0,
    }];
    for c in 4..count {
        body.push(Op::Add {
            dst: acc + 2,
            a: acc + 2,
            b: base + c,
        });
    }
    body.push(Op::StoreOutput {
        slot: 0,
        src: acc + 2,
    });
    body.push(Op::StoreOutput {
        slot: 1,
        src: base + count - 1,
    });
    body.push(Op::StoreOutput { slot: 2, src: 1 });
    body.push(Op::StoreOutput { slot: 3, src: 2 });
    let consts = (0..count).map(|c| (base + c, f32::from(c) * 0.5)).collect();
    (body, consts)
}

#[test]
pub(super) fn rematerializes_overflow_constants_onto_the_fast_path() {
    let (body, consts) = overflow_body(300);
    let raw = frag(with_prologue(body), 330, consts, Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    // 252 is `FAST_REG_LIMIT - 4` written literally: shrinking the margin must fail here.
    assert!(
        optimized.num_regs <= 252,
        "registers {} leave no margin below the 256 cap",
        optimized.num_regs
    );
    assert!(
        !optimized.const_pool.is_empty(),
        "cold constants should rematerialize"
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::LoadConst { .. })),
        "expected rematerialized splats: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn rematerializes_contiguous_ranges_without_splitting_them() {
    // r0/r1 hold 111.25/222.75 and feed one two-lane `VecBin`. They tie with every other
    // constant on use count and win the coldest-first order on register number, so a splat
    // could split this contiguous range: the whole run must be re-materialized in place,
    // lane by lane, or the second lane reads a stale register.
    let mut consts: Vec<(u16, f32)> = (0..300).map(|c| (c, f32::from(c) * 0.5)).collect();
    consts[0].1 = 111.25;
    consts[1].1 = 222.75;
    let mut ops = vec![
        Op::VecBin {
            op: VecBinOp::Add,
            count: 2,
            dst: 300,
            a: 0,
            b: 2,
        },
        Op::LoadInput { dst: 302, slot: 0 },
    ];
    for c in 4..300 {
        ops.push(Op::Add {
            dst: 302,
            a: 302,
            b: c,
        });
    }
    ops.push(Op::StoreOutput { slot: 0, src: 302 });
    ops.push(Op::StoreOutput { slot: 1, src: 300 });
    ops.push(Op::StoreOutput { slot: 2, src: 301 });
    ops.push(Op::StoreOutput { slot: 3, src: 299 });
    let build = |ops: Vec<Op>, const_inits: Vec<(u16, f32)>| CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs: 303,
        const_inits,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        id: super::next_shader_id(),
        reflection: ShaderReflection::default(),
    };
    let mut shader = build(ops.clone(), consts.clone());
    super::allocate_registers(&mut shader);
    assert!(shader.num_regs > 256, "the shader must start past the cap");
    let (before, before_alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());

    super::rematerialize_overflow_constants(&mut shader);
    assert!(shader.num_regs <= 256, "registers {}", shader.num_regs);
    for bits in [111.25f32.to_bits(), 222.75f32.to_bits()] {
        assert!(
            shader.const_pool.contains(&bits),
            "the coldest range lanes should splat"
        );
    }
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::VecBin { count: 2, .. })),
        "the two-lane range must survive: {:?}",
        shader.ops
    );
    verify(&shader).expect("the rematerialized shader verifies");
    let (after, after_alive) = run_fragment(&shader, &[], &[], Lane16::all_ones());
    assert_eq!(bits(before_alive), bits(after_alive));
    for slot in 0..MAX_MRT_OUTPUTS {
        for c in 0..4 {
            assert_eq!(
                bits(before[slot][c]),
                bits(after[slot][c]),
                "slot {slot} channel {c} changed"
            );
        }
    }
}

#[test]
pub(super) fn fuses_step_and_vectorizes_both_operand_orders() {
    // `step(edge, x)` lowers to `Ge` + `And(1.0)`; the fused form must keep edge and x in
    // that order and coalesce each call site into one vector op.
    let one = 6u16;
    let step = |d: u16, m: u16, x: u16, edge: u16| {
        [
            Op::Ge {
                dst: m,
                a: x,
                b: edge,
            },
            Op::And {
                dst: d,
                a: m,
                b: one,
            },
        ]
    };
    let inputs: Vec<Lane16> = (0..12)
        .map(|s| lanes(move |i| ((i * 7 + s * 3) % 11) as f32 * 0.25 - 1.0))
        .collect();
    let run = |body: Vec<Op>| {
        let mut body = body;
        for (slot, src) in (0u16..).zip([30u16, 31, 32, 1]) {
            body.push(Op::StoreOutput { slot, src });
        }
        let raw = frag(
            with_prologue(body),
            48,
            vec![(5, 0.5), (one, 1.0)],
            Vec::new(),
        );
        differential(raw, &[], &inputs, Lane16::all_ones(), None)
    };

    // step(vec3 edge, vec3 x)
    let mut body = (0..3u16)
        .map(|k| Op::LoadInput {
            dst: 20 + k,
            slot: 8 + k,
        })
        .collect::<Vec<_>>();
    for k in 0..3u16 {
        body.extend(step(30 + k, 40 + k, 20 + k, 1 + k));
    }
    let optimized = run(body);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBin {
                op: VecBinOp::Step,
                count: 3,
                ..
            }
        )),
        "step(vec, vec) should coalesce: {:?}",
        optimized.ops
    );

    // step(float edge, vec3 x)
    let mut body = (0..3u16)
        .map(|k| Op::LoadInput {
            dst: 20 + k,
            slot: 8 + k,
        })
        .collect::<Vec<_>>();
    for k in 0..3u16 {
        body.extend(step(30 + k, 40 + k, 20 + k, 5));
    }
    let optimized = run(body);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBinS {
                op: VecBinOp::StepR,
                count: 3,
                ..
            }
        )),
        "step(float, vec) should coalesce with the scalar edge: {:?}",
        optimized.ops
    );

    // step(vec3 edge, float x)
    let mut body = (0..3u16)
        .map(|k| Op::LoadInput {
            dst: 1 + k,
            slot: 8 + k,
        })
        .collect::<Vec<_>>();
    for k in 0..3u16 {
        body.extend(step(30 + k, 40 + k, 5, 1 + k));
    }
    let optimized = run(body);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBinS {
                op: VecBinOp::Step,
                count: 3,
                ..
            }
        )),
        "step(vec, float) should coalesce with the scalar x: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn keeps_ge_when_the_mask_has_another_reader() {
    // The mask feeds a second op, so folding the pair would lose the `0.0` lanes.
    let body = vec![
        Op::Ge {
            dst: 10,
            a: 1,
            b: 5,
        },
        Op::And {
            dst: 20,
            a: 10,
            b: 6,
        },
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 10 },
        Op::StoreOutput { slot: 2, src: 2 },
        Op::StoreOutput { slot: 3, src: 3 },
    ];
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, 0.5), (6, 1.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized.ops.iter().any(|op| matches!(op, Op::Step { .. })),
        "a live mask must keep the `Ge` + `And` pair: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn packs_transcendental_vec_un_ops() {
    let mut body = Vec::new();
    for (group, op) in [
        (
            10u16,
            (|dst, src| Op::Sin { dst, src }) as fn(u16, u16) -> Op,
        ),
        (20, |dst, src| Op::Exp { dst, src }),
        (30, |dst, src| Op::Exp2 { dst, src }),
        (40, |dst, src| Op::Cos { dst, src }),
    ] {
        for k in 0..3u16 {
            body.push(op(group + k, 1 + k));
        }
        // Sum the lanes so the whole run stays live.
        body.push(Op::Add {
            dst: group + 5,
            a: group,
            b: group + 1,
        });
        body.push(Op::Add {
            dst: group + 5,
            a: group + 5,
            b: group + 2,
        });
    }
    body.push(Op::StoreOutput { slot: 0, src: 15 });
    body.push(Op::StoreOutput { slot: 1, src: 25 });
    body.push(Op::StoreOutput { slot: 2, src: 35 });
    body.push(Op::StoreOutput { slot: 3, src: 45 });
    let raw = frag(with_prologue(body), 50, Vec::new(), Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    for op in [VecUnOp::Sin, VecUnOp::Exp, VecUnOp::Exp2, VecUnOp::Cos] {
        assert!(
            optimized.ops.iter().any(
                |candidate| matches!(candidate, Op::VecUn { op: kind, count: 3, .. } if *kind == op)
            ),
            "{op:?} should coalesce: {:?}",
            optimized.ops
        );
    }
}

#[test]
pub(super) fn lowers_masked_moves_after_a_sample() {
    // Sampling reads lane values but never clears `alive`, so the folded constant-true
    // branch's masked moves may become plain moves.
    let body = vec![
        Op::Sample2D {
            dst: 6,
            sampler: 0,
            u: 1,
            v: 2,
        },
        Op::MaskPush { cond: 7, skip: 8 },
        Op::MaskedMov { dst: 20, src: 6 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 1 },
        Op::StoreOutput { slot: 2, src: 2 },
        Op::StoreOutput { slot: 3, src: 3 },
    ];
    let taken = f32::from_bits(u32::MAX);
    let raw = frag(with_prologue(body), 24, vec![(7, taken)], Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedMov { .. })),
        "a sample is not a lane kill: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn keeps_masked_moves_after_a_discard() {
    // A retired lane keeps its old value only through a masked write, so the pair must stay.
    let body = vec![
        Op::Discard,
        Op::MaskPush { cond: 7, skip: 9 },
        Op::MaskedMov { dst: 20, src: 1 },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 1 },
        Op::StoreOutput { slot: 2, src: 2 },
        Op::StoreOutput { slot: 3, src: 3 },
    ];
    let taken = f32::from_bits(u32::MAX);
    let raw = frag(with_prologue(body), 24, vec![(7, taken)], Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskedMov { .. })),
        "a discard must keep the masked write: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn pack_transfer_runs_coalesces_adjacent_transfers() {
    let loads: Vec<Op> = (0..4u16)
        .map(|k| Op::LoadInput {
            dst: 10 + k,
            slot: 2 + k,
        })
        .collect();
    assert_eq!(
        super::pack_transfer_runs(loads, 16),
        vec![Op::VecLoadInput {
            dst: 10,
            slot: 2,
            count: 4
        }]
    );
    let stores: Vec<Op> = (0..3u16)
        .map(|k| Op::StoreOutput {
            slot: 5 + k,
            src: 20 + k,
        })
        .collect();
    assert_eq!(
        super::pack_transfer_runs(stores, 32),
        vec![Op::VecStoreOutput {
            src: 20,
            slot: 5,
            count: 3
        }]
    );
    // Two loads are enough to pack; a lone transfer stays scalar.
    let pair = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
    ];
    assert_eq!(
        super::pack_transfer_runs(pair, 2),
        vec![Op::VecLoadInput {
            dst: 0,
            slot: 0,
            count: 2
        }]
    );
    let single = vec![Op::LoadInput { dst: 0, slot: 0 }];
    assert_eq!(super::pack_transfer_runs(single.clone(), 2), single);
}

#[test]
pub(super) fn pack_transfer_runs_refuses_jump_entries_and_gaps() {
    // A jump into the middle of the run would skip the packed op's first lane.
    let entered = vec![
        Op::LoadInput { dst: 10, slot: 0 },
        Op::LoadInput { dst: 11, slot: 1 },
        Op::Jump { target: 1 },
    ];
    assert!(
        !super::pack_transfer_runs(entered.clone(), 16)
            .iter()
            .any(|op| matches!(op, Op::VecLoadInput { .. })),
        "a jump into the run must keep the scalar loads"
    );
    // A gap in either the register or the slot sequence is not one vec transfer.
    for ops in [
        vec![
            Op::LoadInput { dst: 10, slot: 0 },
            Op::LoadInput { dst: 12, slot: 1 },
        ],
        vec![
            Op::LoadInput { dst: 10, slot: 0 },
            Op::LoadInput { dst: 11, slot: 3 },
        ],
    ] {
        assert!(
            !super::pack_transfer_runs(ops.clone(), 16)
                .iter()
                .any(|op| matches!(op, Op::VecLoadInput { .. })),
            "gapped run {ops:?} must stay scalar"
        );
    }
}

#[test]
pub(super) fn dead_vertex_output_stores_are_dropped() {
    let ops = vec![
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 1, src: 11 },
        Op::StoreOutput { slot: 0, src: 12 },
    ];
    assert_eq!(
        super::eliminate_dead_output_stores(ops, ShaderStage::Vertex),
        vec![
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 0, src: 12 }
        ]
    );
}

#[test]
pub(super) fn dead_output_store_elimination_keeps_early_exits_and_fragment_masks() {
    // The store before an early exit is observable when the exit is taken.
    let ops = vec![
        Op::StoreOutput { slot: 0, src: 10 },
        Op::ExitIf {
            cond: 1,
            flag: 2,
            skip: 3,
        },
        Op::StoreOutput { slot: 0, src: 12 },
    ];
    assert_eq!(
        super::eliminate_dead_output_stores(ops.clone(), ShaderStage::Vertex),
        ops
    );
    // Fragment stores are lane-masked, so an inactive lane keeps the earlier value.
    let ops = vec![
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 0, src: 12 },
    ];
    assert_eq!(
        super::eliminate_dead_output_stores(ops.clone(), ShaderStage::Fragment),
        ops
    );
}

#[test]
pub(super) fn pipeline_drops_overwritten_vertex_stores() {
    let raw = RawShader {
        stage: ShaderStage::Vertex,
        ops: vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mov { dst: 1, src: 0 },
            Op::StoreOutput { slot: 0, src: 0 },
            Op::StoreOutput { slot: 0, src: 1 },
        ],
        num_regs: 2,
        const_inits: Vec::new(),
        uniform_inits: Vec::new(),
        one_reg: 0,
        reflection: ShaderReflection::default(),
    };
    let shader = optimize_and_verify(raw).expect("optimizer accepts the vertex shader");
    let stores = shader
        .ops
        .iter()
        .filter(|op| matches!(op, Op::StoreOutput { slot: 0, .. }))
        .count();
    assert_eq!(
        stores, 1,
        "the overwritten store must be dropped: {:?}",
        shader.ops
    );
}

#[test]
pub(super) fn lhs_splat_sub_and_div_pack_into_reversed_vec_ops() {
    let sub = vec![
        Op::Sub {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Sub {
            dst: 11,
            a: 1,
            b: 3,
        },
        Op::Sub {
            dst: 12,
            a: 1,
            b: 4,
        },
    ];
    assert_eq!(
        super::try_vectorize(&sub),
        Some(Op::VecBinS {
            op: VecBinOp::SubR,
            count: 3,
            dst: 10,
            a: 2,
            s: 1
        })
    );
    let div = vec![
        Op::Div {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Div {
            dst: 11,
            a: 1,
            b: 3,
        },
    ];
    assert_eq!(
        super::try_vectorize(&div),
        Some(Op::VecBinS {
            op: VecBinOp::DivR,
            count: 2,
            dst: 10,
            a: 2,
            s: 1
        })
    );
    // Commutative scalar-on-the-left already packs with the scalar on the right.
    let mul = vec![
        Op::Mul {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Mul {
            dst: 11,
            a: 1,
            b: 3,
        },
        Op::Mul {
            dst: 12,
            a: 1,
            b: 4,
        },
    ];
    assert_eq!(
        super::try_vectorize(&mul),
        Some(Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 10,
            a: 2,
            s: 1
        })
    );
    // A gapped lane sequence must not pack.
    let gapped = vec![
        Op::Sub {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Sub {
            dst: 11,
            a: 1,
            b: 5,
        },
    ];
    assert_eq!(super::try_vectorize(&gapped), None);
}

#[test]
pub(super) fn dot3_chain_fuses_and_respects_extra_reads() {
    let chain = vec![
        Op::Mul {
            dst: 10,
            a: 0,
            b: 4,
        },
        Op::MulAdd {
            dst: 11,
            a: 1,
            b: 5,
            c: 10,
        },
        Op::MulAdd {
            dst: 12,
            a: 2,
            b: 6,
            c: 11,
        },
    ];
    let mut reads = vec![0u32; 32];
    reads[10] = 1;
    reads[11] = 1;
    assert_eq!(
        super::fuse_dot3(chain.clone(), &reads),
        vec![Op::Dot3 {
            dst: 12,
            a: 0,
            b: 4
        }]
    );
    // Per-lane factor order may be swapped, since multiplication commutes.
    let swapped = vec![
        Op::Mul {
            dst: 10,
            a: 0,
            b: 4,
        },
        Op::MulAdd {
            dst: 11,
            a: 5,
            b: 1,
            c: 10,
        },
        Op::MulAdd {
            dst: 12,
            a: 2,
            b: 6,
            c: 11,
        },
    ];
    assert_eq!(
        super::fuse_dot3(swapped, &reads),
        vec![Op::Dot3 {
            dst: 12,
            a: 0,
            b: 4
        }]
    );
    // An intermediate read elsewhere keeps the chain scalar.
    let mut extra = reads.clone();
    extra[10] = 2;
    assert_eq!(super::fuse_dot3(chain.clone(), &extra), chain);
    // A factor range that names a partial sum would read the overwritten value.
    let aliased = vec![
        Op::Mul {
            dst: 10,
            a: 0,
            b: 4,
        },
        Op::MulAdd {
            dst: 11,
            a: 10,
            b: 5,
            c: 10,
        },
        Op::MulAdd {
            dst: 12,
            a: 2,
            b: 6,
            c: 11,
        },
    ];
    assert_eq!(super::fuse_dot3(aliased.clone(), &reads), aliased);
}

#[test]
pub(super) fn lhs_splat_and_dot3_chains_match_the_unoptimized_shader() {
    // r20..22 = 1.5 - v0..2, then dot(r20..22, v1..3) folded through two `MulAdd`s.
    let mut body: Vec<Op> = (0..3u16)
        .map(|k| Op::Sub {
            dst: 20 + k,
            a: 6,
            b: 1 + k,
        })
        .collect();
    body.push(Op::Mul {
        dst: 23,
        a: 20,
        b: 1,
    });
    body.push(Op::MulAdd {
        dst: 24,
        a: 21,
        b: 2,
        c: 23,
    });
    body.push(Op::MulAdd {
        dst: 25,
        a: 22,
        b: 3,
        c: 24,
    });
    body.extend((0..3u16).map(|k| Op::StoreOutput {
        slot: k,
        src: 20 + k,
    }));
    body.push(Op::StoreOutput { slot: 3, src: 25 });
    let raw = frag(with_prologue(body), 26, vec![(6, 1.5)], Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBinS {
                op: VecBinOp::SubR,
                ..
            }
        )),
        "scalar-on-the-left subtraction should pack: {:?}",
        optimized.ops
    );
    assert!(
        optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
        "the mul/muladd chain should fuse into one dot: {:?}",
        optimized.ops
    );
}

pub(super) fn indexed_loads(shader: &CompiledShader) -> usize {
    shader
        .ops
        .iter()
        .chain(&shader.setup_ops)
        .filter(|op| matches!(op, Op::LoadUniformIndexed { .. }))
        .count()
}

#[test]
pub(super) fn dynamic_uniform_float_array_uses_one_indexed_load() {
    let (raw, shader) = compile_frag(
        "precision highp float;
         uniform float u_arr[4];
         void main() {
             int i = int(gl_FragCoord.x);
             gl_FragColor = vec4(u_arr[i], 0.0, 0.0, 1.0);
         }",
    );
    assert!(raw
        .ops
        .iter()
        .any(|op| matches!(op, Op::LoadUniformIndexed { .. })));
    assert!(
        !raw.ops.iter().any(|op| matches!(op, Op::Select { .. })),
        "{:?}",
        raw.ops
    );
    assert_eq!(indexed_loads(&shader), 1, "{:?}", shader.ops);
    let uniforms = [10.0f32, 20.0, 30.0, 40.0];
    let (out, alive) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
    assert!(alive.all_true());
    let want = [
        10.0f32, 20.0, 30.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0,
        40.0, 40.0,
    ];
    assert_eq!(out[0][0].to_array(), want);
}

#[test]
pub(super) fn dynamic_uniform_vec3_array_loads_each_component() {
    let (_, shader) = compile_frag(
        "precision highp float;
         uniform vec3 u_arr[4];
         void main() {
             int i = int(gl_FragCoord.x);
             gl_FragColor = vec4(u_arr[i], 1.0);
         }",
    );
    assert_eq!(indexed_loads(&shader), 3, "{:?}", shader.ops);
    let uniforms: Vec<f32> = (0..12).map(|j| j as f32).collect();
    let (out, _) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
    for lane in 0..16usize {
        let k = lane.min(3);
        for (c, channel) in out[0].iter().take(3).enumerate() {
            assert_eq!(
                channel.to_array()[lane],
                (3 * k + c) as f32,
                "lane {lane} component {c}"
            );
        }
    }
}

#[test]
pub(super) fn dynamic_uniform_mat4_array_loads_each_component() {
    let (_, shader) = compile_frag(
        "precision highp float;
         uniform mat4 u_bones[4];
         void main() {
             int i = int(gl_FragCoord.x);
             gl_FragColor = u_bones[i] * vec4(1.0, 2.0, 3.0, 4.0);
         }",
    );
    assert_eq!(indexed_loads(&shader), 16, "{:?}", shader.ops);
    let uniforms: Vec<f32> = (0..64).map(|j| j as f32 * 0.5).collect();
    let (out, _) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
    let weights = [1.0f32, 2.0, 3.0, 4.0];
    for lane in 0..16usize {
        let k = lane.min(3);
        for r in 0..4 {
            let want: f32 = (0..4)
                .map(|c| uniforms[k * 16 + c * 4 + r] * weights[c])
                .sum();
            let got = out[0][r].to_array()[lane];
            assert!(
                (got - want).abs() < 1e-4,
                "lane {lane} row {r}: {got} vs {want}"
            );
        }
    }
}

#[test]
pub(super) fn dynamic_uniform_index_clamps_out_of_bounds() {
    let uniforms = [10.0f32, 20.0, 30.0, 40.0];
    for (delta, want) in [(100, 40.0f32), (-100, 10.0)] {
        let src = format!(
            "precision highp float;
             uniform float u_arr[4];
             void main() {{
                 int i = int(gl_FragCoord.x) + {delta};
                 gl_FragColor = vec4(u_arr[i], 0.0, 0.0, 1.0);
             }}"
        );
        let (_, shader) = compile_frag(&src);
        let (out, alive) = run_fragment(&shader, &uniforms, &[], Lane16::all_ones());
        assert!(alive.all_true());
        assert_eq!(out[0][0].to_array(), [want; 16], "delta {delta}");
    }
}
