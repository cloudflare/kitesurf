// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer unit tests, fourth group: mix/clamp, smoothstep, classification, and lowering.

use super::*;

#[test]
pub(super) fn coalesces_shared_mul_add_runs_into_two_vec_bins() {
    // r0..2 = v0..2, r4 = v3, r5 = v3; each lane is `a_k * r4 + r5`, so the shared addend
    // has no `VecFmaddS` form and must pack as `VecBinS{Mul}` then `VecBinS{Add}`.
    let mut ops: Vec<Op> = (0..3u16)
        .map(|k| Op::LoadInput { dst: k, slot: k })
        .collect();
    ops.push(Op::LoadInput { dst: 4, slot: 3 });
    ops.push(Op::LoadInput { dst: 5, slot: 3 });
    for k in 0..3u16 {
        ops.push(Op::MulAdd {
            dst: 10 + k,
            a: k,
            b: 4,
            c: 5,
        });
    }
    ops.extend((0..3u16).map(|k| Op::StoreOutput {
        slot: k,
        src: 10 + k,
    }));
    ops.push(Op::StoreOutput { slot: 3, src: 10 });
    let raw = frag(ops, 13, Vec::new(), Vec::new());
    let inputs: Vec<Lane16> = (0..4)
        .map(|s| lanes(|i| 0.5 + s as f32 + i as f32 * 0.25))
        .collect();
    let optimized = differential(raw, &[], &inputs, Lane16::all_ones(), None);
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MulAdd { .. })),
        "shared-addend muladds should pack: {:?}",
        optimized.ops
    );
    let count = |kind: VecBinOp| {
        optimized
            .ops
            .iter()
            .filter(|op| matches!(op, Op::VecBinS { op, count: 3, .. } if *op == kind))
            .count()
    };
    assert_eq!(
        (count(VecBinOp::Mul), count(VecBinOp::Add)),
        (1, 1),
        "{:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn loop_top_flag_rearm_survives_copy_propagation() {
    // `for (i = 0; i < u_n; i++) { if (i == 3) continue; acc += 1; }`, with the loop's
    // `iterating` gate re-armed by a plain `Mov` at the top and cleared by the continue.
    let body = vec![
        Op::Mov { dst: 6, src: 5 },
        Op::Mov { dst: 7, src: 5 },
        Op::Lt { dst: 8, a: 7, b: 0 },
        Op::LoopPush { cond: 8, exit: 17 },
        Op::Mov { dst: 10, src: 9 },
        Op::Eq {
            dst: 12,
            a: 7,
            b: 11,
        },
        Op::MaskPush { cond: 12, skip: 8 },
        Op::MaskedMov { dst: 10, src: 5 },
        Op::MaskPop,
        Op::MaskPush { cond: 10, skip: 12 },
        Op::Add {
            dst: 14,
            a: 6,
            b: 10,
        },
        Op::MaskedMov { dst: 6, src: 14 },
        Op::MaskPop,
        Op::Mov { dst: 15, src: 7 },
        Op::Add {
            dst: 16,
            a: 7,
            b: 9,
        },
        Op::MaskedMov { dst: 7, src: 16 },
        Op::LoopEnd { target: 2 },
        Op::Mov { dst: 1, src: 6 },
        Op::ReturnVec4 { src: 1 },
    ];
    let raw = frag(body, 17, vec![(5, 0.0), (9, 1.0), (11, 3.0)], vec![(0, 0)]);
    let optimized = optimize_and_verify(raw).expect("optimizer accepts the shader");
    let gate = optimized
        .ops
        .iter()
        .find_map(|op| match *op {
            Op::ExitIfCmp { flag, .. } | Op::ExitIf { flag, .. } | Op::EndIfExit { flag, .. } => {
                Some(flag)
            }
            _ => None,
        })
        .expect("the continue lowers to an exit gate");
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(*op, Op::Mov { dst, .. } if dst == gate)),
        "the loop-top re-arm must not be folded into the gate's constant: {:?}",
        optimized.ops
    );
    let (out, alive) = run_fragment(&optimized, &[8.0], &[], Lane16::all_ones());
    assert!(alive.all_true());
    assert_eq!(out[0][0].to_array()[0], 7.0, "continue skips only i == 3");
}

#[test]
pub(super) fn copy_propagation_keeps_read_modify_write_gate_flags() {
    // `ExitIf`, `ExitIfCmp` and `EndIfExit` read and write `flag`; rewriting the read to
    // the preceding copy's source would retarget the write at the constant register.
    let ops = vec![
        Op::Mov { dst: 10, src: 9 },
        Op::ExitIf {
            cond: 7,
            flag: 10,
            skip: 2,
        },
        Op::ExitIfCmp {
            op: CmpOp::Eq,
            a: 7,
            b: 8,
            flag: 10,
            skip: 3,
        },
        Op::EndIfExit { flag: 10, skip: 4 },
    ];
    let mut optimized = ops.clone();
    super::propagate_copies(&mut optimized, &mut super::Scratch::default());
    assert_eq!(optimized, ops);
}

#[test]
pub(super) fn ten_thousand_op_straight_line_block_optimizes_quickly() {
    // Every `t_k = a_k * b_k` has one use, far after its definition, so the `MulAdd`
    // fusion scan must stop at its local window instead of rescanning the block.
    let n = 5_000u16;
    let mut ops = vec![Op::Mov { dst: 1, src: 0 }];
    ops.extend((0..n).map(|k| Op::Mul {
        dst: n + k,
        a: k,
        b: k + 1,
    }));
    ops.extend((0..n).map(|k| Op::Add {
        dst: 1,
        a: 1,
        b: n + k,
    }));
    ops.push(Op::StoreOutput { slot: 0, src: 1 });
    assert!(
        ops.len() >= 10_000,
        "the block must be 10k ops: {}",
        ops.len()
    );
    let started = std::time::Instant::now();
    let optimized = optimize_and_verify(frag(ops, 2 * n, Vec::new(), Vec::new()))
        .expect("a 10k-op straight-line block optimizes");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "took {elapsed:?}"
    );
    assert!(optimized.ops.len() <= 10_010, "{}", optimized.ops.len());
}

#[test]
pub(super) fn constant_branches_fold_every_arm_shape_in_one_sweep() {
    let truthy = vec![(0u16, f32::from_bits(u32::MAX))];
    // Taken, no `else`: the push and the pop go, and the body's masked move is unmasked.
    let mut shader = compiled_shader(
        vec![
            Op::MaskPush { cond: 0, skip: 2 },
            Op::MaskedMov { dst: 5, src: 6 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 5 },
        ],
        8,
        truthy.clone(),
    );
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    assert_eq!(
        shader.ops,
        vec![
            Op::Mov { dst: 5, src: 6 },
            Op::StoreOutput { slot: 0, src: 5 }
        ]
    );

    // Taken with an `else`: only the then arm survives, and its masked move is unmasked.
    let mut shader = compiled_shader(
        vec![
            Op::MaskPush { cond: 0, skip: 2 },
            Op::MaskedMov { dst: 5, src: 6 },
            Op::MaskElse { skip: 4 },
            Op::MaskedMov { dst: 7, src: 8 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 5 },
        ],
        9,
        truthy,
    );
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    assert_eq!(
        shader.ops,
        vec![
            Op::Mov { dst: 5, src: 6 },
            Op::StoreOutput { slot: 0, src: 5 }
        ]
    );

    // Not taken with an `else`: the then arm goes and the else arm's move is unmasked.
    let mut shader = compiled_shader(
        vec![
            Op::MaskPush { cond: 0, skip: 2 },
            Op::MaskedMov { dst: 5, src: 6 },
            Op::MaskElse { skip: 4 },
            Op::MaskedMov { dst: 7, src: 8 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 7 },
        ],
        9,
        vec![(0u16, 0.0)],
    );
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    assert_eq!(
        shader.ops,
        vec![
            Op::Mov { dst: 7, src: 8 },
            Op::StoreOutput { slot: 0, src: 7 }
        ]
    );

    // A retired lane keeps the surviving arm masked: `discard` before the branch means the
    // push may have masked lanes, so the write must stay conditional.
    let mut shader = compiled_shader(
        vec![
            Op::Discard,
            Op::MaskPush { cond: 0, skip: 3 },
            Op::MaskedMov { dst: 5, src: 6 },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 5 },
        ],
        8,
        vec![(0u16, f32::from_bits(u32::MAX))],
    );
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    assert_eq!(
        shader.ops,
        vec![
            Op::Discard,
            Op::MaskedMov { dst: 5, src: 6 },
            Op::StoreOutput { slot: 0, src: 5 }
        ]
    );

    // A constant branch inside a kept arm folds on the next sweep, where its own depth is 0,
    // so its masked move is unmasked too.
    let mut shader = compiled_shader(
        vec![
            Op::MaskPush { cond: 0, skip: 4 },
            Op::MaskPush { cond: 0, skip: 3 },
            Op::MaskedMov { dst: 5, src: 6 },
            Op::MaskPop,
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 5 },
        ],
        8,
        vec![(0u16, f32::from_bits(u32::MAX))],
    );
    super::fold_constant_branches(&mut shader, &mut super::Scratch::default());
    assert_eq!(
        shader.ops,
        vec![
            Op::Mov { dst: 5, src: 6 },
            Op::StoreOutput { slot: 0, src: 5 }
        ]
    );
}

#[test]
pub(super) fn ten_thousand_ops_of_dead_branches_fold_in_one_sweep() {
    // Every `if (0.0)` is a `MaskPush` over a constant-false register. One sweep collects all
    // of them and compacts once, instead of cloning and rescanning the stream per branch.
    let branches = 2_500u16;
    let mut ops = Vec::with_capacity(branches as usize * 4 + 1);
    for k in 0..branches {
        let dst = 10 + k;
        let at = ops.len() as u32;
        ops.push(Op::MaskPush {
            cond: 0,
            skip: at + 3,
        });
        ops.push(Op::Mov { dst, src: dst + 1 });
        ops.push(Op::Mov {
            dst: dst + 1,
            src: dst,
        });
        ops.push(Op::MaskPop);
    }
    ops.push(Op::StoreOutput { slot: 0, src: 1 });
    assert!(
        ops.len() >= 10_000,
        "the block must be 10k ops: {}",
        ops.len()
    );
    let started = std::time::Instant::now();
    let optimized = optimize_and_verify(frag(ops, 2 * branches + 16, vec![(0, 0.0)], Vec::new()))
        .expect("a 10k-op dead-branch shader optimizes");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "took {elapsed:?}"
    );
    assert!(
        !optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MaskPush { .. } | Op::MaskPop)),
        "every constant branch folds: {} ops left",
        optimized.ops.len()
    );
}

#[test]
pub(super) fn many_masked_ifs_in_one_loop_convert_in_bounded_time() {
    // A chain of 2 000 masked `if`s in one loop: the taint closure used to re-scan the whole
    // body once per register it added. The worklist visits each op once and stops at
    // `MAX_IF_TAINT`, so the pass stays linear in the ops it actually touches.
    let count = 2_000u16;
    let mut ops = Vec::with_capacity(count as usize * 4 + 2);
    ops.push(Op::LoopPush {
        cond: 1,
        exit: 4 * u32::from(count) + 2,
    });
    for k in 0..count {
        let dst = 10 + k;
        let at = ops.len() as u32;
        ops.push(Op::MaskPush {
            cond: 2,
            skip: at + 2,
        });
        ops.push(Op::MaskedAdd {
            dst,
            a: dst,
            b: dst + 1,
        });
        ops.push(Op::MaskPop);
        ops.push(Op::Add {
            dst: dst + 1,
            a: dst,
            b: 3,
        });
    }
    ops.push(Op::LoopEnd { target: 0 });
    let mut next = 10 + count as usize + 2;
    let started = std::time::Instant::now();
    let out = super::if_convert(&ops, &mut next, &[], true, &mut super::RegRefs::default())
        .expect("the shader has `MaskPush` heads");
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "took {elapsed:?}"
    );
    assert_eq!(
        out.len(),
        ops.len(),
        "the taint chain exceeds MAX_IF_TAINT, so nothing converts"
    );
    assert!(out.iter().any(|op| matches!(op, Op::LoopEnd { .. })));
}

#[test]
pub(super) fn fuse_mul_add_scans_only_its_local_window() {
    let n = 5_000u16;
    let mut ops = vec![Op::Mov { dst: 1, src: 0 }];
    ops.extend((0..n).map(|k| Op::Mul {
        dst: n + k,
        a: k,
        b: k + 1,
    }));
    ops.extend((0..n).map(|k| Op::Add {
        dst: 1,
        a: 1,
        b: n + k,
    }));
    let regs = 2 * n as usize;
    let use_count = super::count_reads(&ops, regs);
    let write_count = super::count_writes(&ops, regs);
    let started = std::time::Instant::now();
    let fused = super::fuse_mul_add(ops.clone(), &use_count, &write_count);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "took {elapsed:?}"
    );
    assert_eq!(
        fused.len(),
        ops.len(),
        "every use is outside the local window"
    );
}

#[test]
pub(super) fn mix_and_clamp_fusion_rejects_clobbered_temps() {
    let reads = vec![1u32; 64];
    let mix = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 40,
            a: 21,
            b: 20,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 30,
            a: 40,
            s: 22,
            c: 20,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(mix.0, mix.1, &reads),
        Some(Op::VecMixS {
            dst: 30,
            a: 20,
            b: 21,
            t: 22,
            count: 2
        })
    );
    // Negative controls: a temp that aliases `t` or `a`, a count mismatch, a second read, and
    // a clamp whose temp aliases `hi` must all stay as the two-op lowering.
    let clobber_t = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 22,
            a: 21,
            b: 20,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 30,
            a: 22,
            s: 22,
            c: 20,
        },
    );
    assert_eq!(super::fuse_mix_pair(clobber_t.0, clobber_t.1, &reads), None);
    let clobber_a = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 20,
            a: 21,
            b: 20,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 30,
            a: 20,
            s: 22,
            c: 20,
        },
    );
    assert_eq!(super::fuse_mix_pair(clobber_a.0, clobber_a.1, &reads), None);
    let count_mismatch = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 3,
            dst: 40,
            a: 21,
            b: 20,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 30,
            a: 40,
            s: 22,
            c: 20,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(count_mismatch.0, count_mismatch.1, &reads),
        None
    );
    let mut twice = reads.clone();
    twice[41] = 2;
    assert_eq!(super::fuse_mix_pair(mix.0, mix.1, &twice), None);
    let clamp = (
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 40,
            a: 20,
            s: 22,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 30,
            a: 40,
            s: 23,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(clamp.0, clamp.1, &reads),
        Some(Op::VecClampS {
            dst: 30,
            src: 20,
            lo: 22,
            hi: 23,
            count: 2
        })
    );
    let clamp_hi = (
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 23,
            a: 20,
            s: 22,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 30,
            a: 23,
            s: 23,
        },
    );
    assert_eq!(super::fuse_mix_pair(clamp_hi.0, clamp_hi.1, &reads), None);
}

/// Runs `ops` on the real VM (fast path) and returns every output lane's bits.
pub(super) fn output_bits(ops: Vec<Op>, inputs: &[Lane16]) -> Vec<[u32; 16]> {
    let mut shader = frag(ops, 64, Vec::new(), Vec::new()).unoptimized();
    shader.reflection.builtin_mask = loaded_builtin_mask(&shader.ops);
    let (out, _) = run_fragment(&shader, &[], inputs, Lane16::all_ones());
    out.iter().flatten().map(|lane| bits(*lane)).collect()
}

#[test]
pub(super) fn mix_and_clamp_fusion_rejects_a_destination_that_clobbers_a_source() {
    let reads = vec![1u32; 64];
    // mix: `dst = a + 1` writes `a`'s next lane before the fused loop reads it.
    let mix_over_a = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 4,
            dst: 60,
            a: 25,
            b: 24,
        },
        Op::VecFmaddS {
            count: 4,
            dst: 21,
            a: 60,
            s: 40,
            c: 24,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(mix_over_a.0, mix_over_a.1, &reads),
        None
    );
    // mix: `t` inside `dst..dst + count` with `dst` disjoint from both vector sources.
    let mix_t_in_dst = (
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 4,
            dst: 60,
            a: 30,
            b: 35,
        },
        Op::VecFmaddS {
            count: 4,
            dst: 21,
            a: 60,
            s: 22,
            c: 35,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(mix_t_in_dst.0, mix_t_in_dst.1, &reads),
        None
    );
    // clamp: `dst = src + 1`.
    let clamp_over_src = (
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 4,
            dst: 60,
            a: 20,
            s: 40,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 4,
            dst: 21,
            a: 60,
            s: 41,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(clamp_over_src.0, clamp_over_src.1, &reads),
        None
    );
    // clamp: `lo` inside `dst..dst + count`.
    let clamp_lo_in_dst = (
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 4,
            dst: 60,
            a: 20,
            s: 41,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 4,
            dst: 40,
            a: 60,
            s: 50,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(clamp_lo_in_dst.0, clamp_lo_in_dst.1, &reads),
        None
    );
    // clamp: `hi` inside `dst..dst + count`.
    let clamp_hi_in_dst = (
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 4,
            dst: 60,
            a: 20,
            s: 30,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 4,
            dst: 40,
            a: 60,
            s: 42,
        },
    );
    assert_eq!(
        super::fuse_mix_pair(clamp_hi_in_dst.0, clamp_hi_in_dst.1, &reads),
        None
    );
}

#[test]
pub(super) fn allowed_mix_and_clamp_fusions_match_the_unfused_vm() {
    let reads = vec![1u32; 64];
    let inputs = varyings();
    let load = [
        Op::VecLoadInput {
            dst: 20,
            slot: 0,
            count: 4,
        },
        Op::VecLoadInput {
            dst: 24,
            slot: 1,
            count: 4,
        },
        Op::VecLoadInput {
            dst: 28,
            slot: 2,
            count: 4,
        },
        Op::VecLoadInput {
            dst: 32,
            slot: 3,
            count: 4,
        },
    ];
    // (pair, dst, extra register to compare): disjoint, exact `dst == a`, and `dst == b`.
    let cases: [(Op, Op, u16); 5] = [
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 4,
                dst: 60,
                a: 24,
                b: 20,
            },
            Op::VecFmaddS {
                count: 4,
                dst: 40,
                a: 60,
                s: 28,
                c: 20,
            },
            40,
        ),
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 4,
                dst: 60,
                a: 24,
                b: 20,
            },
            Op::VecFmaddS {
                count: 4,
                dst: 20,
                a: 60,
                s: 28,
                c: 20,
            },
            20,
        ),
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count: 4,
                dst: 60,
                a: 24,
                b: 20,
            },
            Op::VecFmaddS {
                count: 4,
                dst: 24,
                a: 60,
                s: 28,
                c: 20,
            },
            24,
        ),
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 4,
                dst: 60,
                a: 20,
                s: 28,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 4,
                dst: 40,
                a: 60,
                s: 32,
            },
            40,
        ),
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count: 4,
                dst: 60,
                a: 20,
                s: 28,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: 4,
                dst: 20,
                a: 60,
                s: 32,
            },
            20,
        ),
    ];
    for (first, second, dst) in cases {
        let fused = super::fuse_mix_pair(first, second, &reads)
            .unwrap_or_else(|| panic!("{first:?} + {second:?} fuses"));
        let mut pair = load.to_vec();
        pair.extend([first, second]);
        let mut single = load.to_vec();
        single.push(fused);
        // Compare the destination plus every input range, bit for bit.
        for (slot, src) in [(0u16, dst), (4, 20), (8, 24), (12, 28)] {
            pair.push(Op::VecStoreOutput {
                src,
                slot,
                count: 4,
            });
            single.push(Op::VecStoreOutput {
                src,
                slot,
                count: 4,
            });
        }
        assert_eq!(
            output_bits(pair, &inputs),
            output_bits(single, &inputs),
            "{fused:?} differs from its two-op lowering"
        );
    }
}

#[test]
pub(super) fn mix_fusion_skips_a_jump_into_the_pair() {
    let pair = vec![
        Op::VecBin {
            op: VecBinOp::Sub,
            count: 2,
            dst: 40,
            a: 21,
            b: 20,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 30,
            a: 40,
            s: 22,
            c: 20,
        },
    ];
    assert_eq!(
        super::fuse_mix_clamp(&pair, 64, &mut super::Scratch::default())
            .expect("the pair fuses")
            .len(),
        1,
        "the pair fuses"
    );
    let mut jumped = pair.clone();
    jumped.push(Op::Jump { target: 1 });
    let kept = super::fuse_mix_clamp(&jumped, 64, &mut super::Scratch::default())
        .unwrap_or_else(|| jumped.clone());
    assert_eq!(
        kept.len(),
        3,
        "a jump target on the second op blocks fusion"
    );
    assert!(matches!(kept[0], Op::VecBin { .. }));
}

pub(super) const FOG_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_world;
uniform float u_useFog;
uniform vec3 u_fogColor;
out vec4 fragColor;
void main(){
  vec3 color = vec3(0.25, 0.5, 0.75);
  if (u_useFog > 0.5) {
    float d = length(v_world);
    color = mix(color, u_fogColor, clamp(exp(-d), 0.0, 1.0));
  }
  fragColor = vec4(color, 1.0);
}
"#;

pub(super) fn fog_fragment() -> RawShader {
    crate::shader::glsl::compile_stage(FOG_FS, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("the fog fragment compiles")
}

pub(super) fn fog_inputs() -> Vec<Lane16> {
    vec![
        lanes(|i| i as f32 * 0.25),
        lanes(|i| i as f32 * -0.5 + 1.0),
        lanes(|i| 2.0 + i as f32),
    ]
}

#[test]
pub(super) fn constant_uniform_branches_fold_away_and_stay_bit_exact() {
    let raw = fog_fragment();
    let uniform = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .expect(name)
            .offset
    };
    let (use_fog, fog_color) = (
        u32::from(uniform("u_useFog")),
        uniform("u_fogColor") as usize,
    );
    assert_eq!(
        super::branch_uniform_slots(&raw),
        [use_fog],
        "the `if` gate is the one slot"
    );
    assert!(super::branch_uniform_slots(&frag(Vec::new(), 0, Vec::new(), Vec::new())).is_empty());

    let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    uniforms[fog_color..fog_color + 3].copy_from_slice(&[0.9, 0.2, 0.1]);
    let inputs = fog_inputs();
    let plain = optimize_and_verify(raw.clone()).expect("the unspecialized shader optimizes");

    let fog_off = super::specialize_uniforms(&raw, &[(use_fog, 0.0)]).expect("fog off");
    let fog_on = super::specialize_uniforms(&raw, &[(use_fog, 1.0)]).expect("fog on");
    // The branch, its mask and the `exp`/`mix` behind it are gone when fog is off.
    assert!(
        fog_off.op_count() * 2 < plain.op_count(),
        "{} vs {}",
        fog_off.op_count(),
        plain.op_count()
    );
    assert!(fog_off.ops.iter().all(|op| !matches!(
        op,
        Op::MaskPush { .. }
            | Op::Exp { .. }
            | Op::VecMixS { .. }
            | Op::VecUn {
                op: VecUnOp::Exp,
                ..
            }
    )));
    assert!(fog_on
        .ops
        .iter()
        .all(|op| !matches!(op, Op::MaskPush { .. })));
    for shader in [&fog_off, &fog_on] {
        assert!(shader
            .uniform_inits
            .iter()
            .all(|&(_, slot)| u32::from(slot) != use_fog));
    }

    for (value, specialized) in [(0.0f32, &fog_off), (1.0, &fog_on)] {
        uniforms[use_fog as usize] = value;
        let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
        let (got, got_alive) = run_fragment(specialized, &uniforms, &inputs, Lane16::all_ones());
        assert_eq!(bits(want_alive), bits(got_alive), "u_useFog={value} lanes");
        for slot in 0..MAX_MRT_OUTPUTS {
            for channel in 0..4 {
                assert_eq!(
                    bits(want[slot][channel]),
                    bits(got[slot][channel]),
                    "u_useFog={value} slot {slot} channel {channel}"
                );
            }
        }
    }
}

pub(super) const GATED_SAMPLE_FS: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform float u_detail;
out vec4 fragColor;
void main(){
  vec4 color = vec4(v_uv, 0.0, 1.0);
  if (u_detail > 0.5) { color = texture(u_tex, v_uv); }
  fragColor = color;
}
"#;

#[test]
pub(super) fn a_constant_gate_removes_a_dead_texture_fetch() {
    let raw =
        crate::shader::glsl::compile_stage(GATED_SAMPLE_FS, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("the gated sample fragment compiles");
    let slot = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_detail")
        .expect("u_detail")
        .offset;
    let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
    assert!(
        plain.ops.iter().any(|op| matches!(op, Op::Sample2D { .. })),
        "{:?}",
        plain.ops
    );

    let off = super::specialize_uniforms(&raw, &[(u32::from(slot), 0.0)]).expect("gate off");
    assert!(
        off.ops.iter().all(|op| !matches!(op, Op::Sample2D { .. })),
        "a fetch no lane can reach is gone: {:?}",
        off.ops
    );
    let on = super::specialize_uniforms(&raw, &[(u32::from(slot), 1.0)]).expect("gate on");
    assert!(
        on.ops.iter().any(|op| matches!(op, Op::Sample2D { .. })),
        "the reachable fetch stays"
    );

    let inputs = vec![lanes(|i| i as f32 * 0.125), lanes(|i| i as f32 * 0.25)];
    let uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
    let (got, got_alive) = run_fragment(&off, &uniforms, &inputs, Lane16::all_ones());
    assert_eq!(bits(want_alive), bits(got_alive));
    for slot in 0..MAX_MRT_OUTPUTS {
        for channel in 0..4 {
            assert_eq!(bits(want[slot][channel]), bits(got[slot][channel]));
        }
    }
}

pub(super) fn compiled_stage(src: &str, stage: ShaderStage) -> CompiledShader {
    let raw = crate::shader::glsl::compile_stage(src, stage, GlApi::WebGl2).expect("compiles");
    optimize_and_verify(raw).expect("optimizes")
}

#[test]
pub(super) fn real_site_shaders_leave_no_redundant_ops() {
    const MAPLIBRE_FS: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
uniform vec4 u_color;
uniform float u_opacity;
out vec4 fragColor;
void main() {
  fragColor = u_color * u_opacity;
}
"#;
    let raw = crate::shader::glsl::compile_stage(MAPLIBRE_FS, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("maplibre fill compiles");
    let offset = |name: &str| {
        raw.reflection
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("{name} uniform"))
            .offset as usize
    };
    let (color, opacity) = (offset("u_color"), offset("u_opacity"));
    let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    uniforms[color..color + 4].copy_from_slice(&[0.2, 0.4, 0.6, 1.0]);
    for value in [0.0f32, 0.5, 0.85, 1.0, -0.5, f32::NAN] {
        uniforms[opacity] = value;
        let optimized = differential(raw.clone(), &uniforms, &[], Lane16::all_ones(), None);
        assert!(
            matches!(
                optimized.setup_ops.as_slice(),
                [Op::VecBinS {
                    op: VecBinOp::Mul,
                    count: 4,
                    ..
                }]
            ),
            "uniform multiply should pack into one vector setup op: {:?}",
            optimized.setup_ops
        );
        assert!(
            matches!(optimized.ops.as_slice(), [Op::ReturnVec4 { .. }]),
            "the body should only return the setup color: {:?}",
            optimized.ops
        );
        // `TrivialFragment` has no uniform-expression variant: `UniformColor` reads raw
        // `fs_uniforms` slots, so classifying this as a uniform color would ignore `u_opacity`.
        assert_eq!(optimized.reflection.trivial, None);
    }

    const BLOOM_BLUR_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uDir;
out vec4 fragColor;
void main() {
  vec3 sum = texture(uTex, vUv).rgb * 0.1346;
  sum += (texture(uTex, vUv + uDir * 1.0).rgb + texture(uTex, vUv - uDir * 1.0).rgb) * 0.1273;
  sum += (texture(uTex, vUv + uDir * 2.0).rgb + texture(uTex, vUv - uDir * 2.0).rgb) * 0.1078;
  sum += (texture(uTex, vUv + uDir * 3.0).rgb + texture(uTex, vUv - uDir * 3.0).rgb) * 0.0816;
  sum += (texture(uTex, vUv + uDir * 4.0).rgb + texture(uTex, vUv - uDir * 4.0).rgb) * 0.0553;
  sum += (texture(uTex, vUv + uDir * 5.0).rgb + texture(uTex, vUv - uDir * 5.0).rgb) * 0.0336;
  sum += (texture(uTex, vUv + uDir * 6.0).rgb + texture(uTex, vUv - uDir * 6.0).rgb) * 0.0182;
  sum += (texture(uTex, vUv + uDir * 7.0).rgb + texture(uTex, vUv - uDir * 7.0).rgb) * 0.0088;
  fragColor = vec4(sum, 1.0);
}
"#;
    let bloom = compiled_stage(BLOOM_BLUR_FS, ShaderStage::Fragment);
    assert!(
        bloom.ops.iter().all(|op| !matches!(
            op,
            Op::Mov { .. } | Op::VecMov { .. } | Op::MaskedMov { .. } | Op::VecMaskedMov { .. }
        )),
        "no copies should survive in the blur body: {:?}",
        bloom.ops
    );
    assert!(
        bloom
            .setup_ops
            .iter()
            .all(|op| !matches!(op, Op::Mul { .. })),
        "the tap-direction multiplies should pack into vector setup ops: {:?}",
        bloom.setup_ops
    );

    const SKIN_DEPTH_VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec2 vUv;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vUv = aPos.xy * 0.5 + 0.5;
  gl_Position = uLightViewProj * uModel * p;
}
"#;
    let depth = compiled_stage(SKIN_DEPTH_VS, ShaderStage::Vertex);
    assert_eq!(
        depth
            .ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::IntUn {
                    op: IntUnOp::FloatToInt,
                    ..
                }
            ))
            .count(),
        8,
        "each bone keeps only the two int() conversions: {:?}",
        depth.ops
    );
    assert!(
        depth.setup_ops.iter().all(|op| matches!(
            op,
            Op::VecBinS { .. } | Op::VecFmaddS { .. } | Op::VecFmadd { .. }
        )),
        "the hoisted matrix product should vectorize: {:?}",
        depth.setup_ops
    );

    const SKIN_CHAR_VS: &str = r#"#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec4 aBoneIds;
layout(location = 3) in vec4 aWeights;
uniform sampler2D uBoneTexture;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vNormal;
out vec3 vWorld;
out vec4 vShadowCoord;
mat4 getBoneMatrix(float index) {
  ivec2 size = textureSize(uBoneTexture, 0);
  int j = int(floor(index + 0.5)) * 4;
  int x = int(mod(float(j), float(size.x)));
  int y = j / size.x;
  vec4 v0 = texelFetch(uBoneTexture, ivec2(x, y), 0);
  vec4 v1 = texelFetch(uBoneTexture, ivec2(x + 1, y), 0);
  vec4 v2 = texelFetch(uBoneTexture, ivec2(x + 2, y), 0);
  vec4 v3 = texelFetch(uBoneTexture, ivec2(x + 3, y), 0);
  return mat4(v0, v1, v2, v3);
}
void main() {
  mat4 b0 = getBoneMatrix(aBoneIds.x);
  mat4 b1 = getBoneMatrix(aBoneIds.y);
  mat4 b2 = getBoneMatrix(aBoneIds.z);
  mat4 b3 = getBoneMatrix(aBoneIds.w);
  vec4 p = b0 * vec4(aPos, 1.0) * aWeights.x
         + b1 * vec4(aPos, 1.0) * aWeights.y
         + b2 * vec4(aPos, 1.0) * aWeights.z
         + b3 * vec4(aPos, 1.0) * aWeights.w;
  vec4 n = b0 * vec4(aNormal, 0.0) * aWeights.x
         + b1 * vec4(aNormal, 0.0) * aWeights.y
         + b2 * vec4(aNormal, 0.0) * aWeights.z
         + b3 * vec4(aNormal, 0.0) * aWeights.w;
  vec4 world = uModel * p;
  vNormal = (uModel * vec4(n.xyz, 0.0)).xyz;
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}
"#;
    let character = compiled_stage(SKIN_CHAR_VS, ShaderStage::Vertex);
    assert_eq!(
        character
            .ops
            .iter()
            .filter(|op| matches!(
                op,
                Op::IntUn {
                    op: IntUnOp::FloatToInt,
                    ..
                }
            ))
            .count(),
        8,
        "each bone keeps only the two int() conversions: {:?}",
        character.ops
    );

    const OCEAN_SKY_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vColor;
out vec4 fragColor;
void main() {
  fragColor = vec4(vColor, 1.0);
}
"#;
    let sky = compiled_stage(OCEAN_SKY_FS, ShaderStage::Fragment);
    assert_eq!(
        sky.reflection.trivial, None,
        "vec3 varying plus constant alpha"
    );

    const OCEAN_WATER_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vView;
uniform vec3 uSunDir;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = vView;
  float ndv = max(dot(N, V), 0.0);
  float f = 1.0 - ndv;
  float fresnel = 0.02 + 0.98 * f * f * f * f * f;
  vec3 R = reflect(-V, N);
  float sunDot = max(dot(R, uSunDir), 0.0);
  vec3 skyRefl = mix(
    vec3(0.06, 0.14, 0.30),
    vec3(0.52, 0.70, 0.95),
    clamp(R.y * 0.5 + 0.5, 0.0, 1.0)
  );
  skyRefl += vec3(1.0, 0.85, 0.65) * sunDot * sunDot * sunDot * sunDot;
  vec3 col = mix(vec3(0.01, 0.05, 0.09), skyRefl * 1.4, fresnel);
  vec3 H = normalize(uSunDir + V);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  col += vec3(1.0, 0.9, 0.75) * sp * 2.0;
  fragColor = vec4(col, 1.0);
}
"#;
    let raw =
        crate::shader::glsl::compile_stage(OCEAN_WATER_FS, ShaderStage::Fragment, GlApi::WebGl2)
            .expect("ocean water compiles");
    let sun = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "uSunDir")
        .expect("uSunDir")
        .offset as usize;
    let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    uniforms[sun..sun + 3].copy_from_slice(&[0.4, 0.8, 0.2]);
    let inputs: Vec<Lane16> = (0..6)
        .map(|s| lanes(|i| i as f32 * 0.01 + s as f32 * 0.1))
        .collect();
    // `fuse_mix_clamp` lowers `mix` to `a + (b - a) * t` (and FMA fusion rounds once), so
    // compare with the same ULP tolerance the other fused shaders use.
    let water = differential(raw, &uniforms, &inputs, Lane16::all_ones(), Some(1e-5));
    assert!(
        water.ops.iter().all(|op| !matches!(
            op,
            Op::Mov { .. } | Op::VecMov { .. } | Op::MaskedMov { .. } | Op::VecMaskedMov { .. }
        )),
        "no copies should survive in the water body: {:?}",
        water.ops
    );

    const OCEAN_WATER_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform vec3 uEye;
uniform float uTime;
out vec3 vNormal;
out vec3 vView;
float waveHeight(vec2 p) {
  float h = 0.22 * sin(p.x * 0.8 + uTime * 0.7);
  h += 0.14 * sin(p.y * 1.1 - uTime * 0.5 + p.x * 0.3);
  h += 0.08 * sin((p.x + p.y) * 1.9 + uTime * 1.1);
  h += 0.04 * cos(p.x * 2.7 - p.y * 2.1 + uTime * 0.9);
  return h;
}
void main() {
  vec2 xz = vec2(aPos.x * 12.0, aPos.y * 14.0 - 8.0);
  float h = waveHeight(xz);
  float e = 0.05;
  float hx = waveHeight(xz + vec2(e, 0.0));
  float hz = waveHeight(xz + vec2(0.0, e));
  vNormal = normalize(vec3(-(hx - h) / e, 1.0, -(hz - h) / e));
  vec3 world = vec3(xz.x, h, xz.y);
  vView = normalize(uEye - world);
  gl_Position = uViewProj * vec4(world, 1.0);
}
"#;
    let water_vs = compiled_stage(OCEAN_WATER_VS, ShaderStage::Vertex);
    assert!(water_vs.num_regs < 64, "{} registers", water_vs.num_regs);
}

#[test]
pub(super) fn specializing_no_uniform_matches_the_plain_optimizer() {
    let raw = fog_fragment();
    let plain = optimize_and_verify(raw.clone()).expect("unspecialized");
    let untouched = super::specialize_uniforms(&raw, &[]).expect("nothing to specialize");
    assert_eq!(untouched.op_count(), plain.op_count());
    let mut uniforms = vec![0.0f32; raw.reflection.uniform_f32_count as usize];
    let inputs = fog_inputs();
    for value in [0.0f32, 1.0] {
        let use_fog = raw
            .reflection
            .uniforms
            .iter()
            .find(|u| u.name == "u_useFog")
            .expect("u_useFog")
            .offset;
        uniforms[use_fog as usize] = value;
        let (want, want_alive) = run_fragment(&plain, &uniforms, &inputs, Lane16::all_ones());
        let (got, got_alive) = run_fragment(&untouched, &uniforms, &inputs, Lane16::all_ones());
        assert_eq!(bits(want_alive), bits(got_alive));
        for slot in 0..MAX_MRT_OUTPUTS {
            for channel in 0..4 {
                assert_eq!(bits(want[slot][channel]), bits(got[slot][channel]));
            }
        }
    }
}

pub(super) const UBO_PRELUDE: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  mat4 u_projection_fallback_matrix;
  vec4 u_projection_tile_mercator_coords;
  vec4 u_projection_clipping_plane;
  vec4 u_projection_tile_origin;
  vec2 u_projection_tile_origin_position;
  float u_projection_transition;
  int u_projection_clip_antimeridian;
};
layout(std140) uniform FrameUBO {
  vec2 u_units_to_pixels;
  vec2 u_world_size;
  float u_camera_to_center_distance;
  float u_symbol_fade_change;
  float u_aspect_ratio;
  float u_device_pixel_ratio;
  vec2 u_viewport_size;
  vec2 u_pixel_extrude_scale;
  float u_pitch;
};
"#;

#[test]
pub(super) fn uniform_only_fragment_shaders_with_unused_ubos_classify() {
    let source = format!(
        "{UBO_PRELUDE}uniform vec4 u_color;\nuniform float u_opacity;\nout vec4 fragColor;\nvoid main() {{ fragColor = u_color; }}\n"
    );
    let raw = crate::shader::glsl::compile_stage(&source, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("uniform copy compiles");
    let slot = raw
        .reflection
        .uniforms
        .iter()
        .find(|u| u.name == "u_color")
        .expect("u_color")
        .offset;
    assert!(
        slot >= 64,
        "u_color should sit past the six-bit field, got {slot}"
    );
    let optimized = differential(raw.clone(), &[], &[], Lane16::all_ones(), None);
    assert_eq!(
        optimized.reflection.trivial,
        Some(TrivialFragment::UniformColor {
            uniform_offset: slot
        })
    );

    // A literal identity multiply folds away, leaving the uniform copy to classify.
    let identity = source.replace("fragColor = u_color;", "fragColor = u_color * 1.0;");
    let raw = crate::shader::glsl::compile_stage(&identity, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("identity multiply compiles");
    let optimized = optimize_and_verify(raw).expect("identity optimizes");
    assert_eq!(
        optimized.reflection.trivial,
        Some(TrivialFragment::UniformColor {
            uniform_offset: slot
        })
    );

    // A uniform expression is not a raw uniform copy: `UniformColor` would ignore opacity.
    let multiply = source.replace("fragColor = u_color;", "fragColor = u_color * u_opacity;");
    let raw = crate::shader::glsl::compile_stage(&multiply, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("uniform multiply compiles");
    let optimized = optimize_and_verify(raw).expect("uniform multiply optimizes");
    assert_eq!(optimized.reflection.trivial, None);

    // Varying and sampler inputs stay on their own patterns, never a uniform color.
    let varying = format!(
        "{UBO_PRELUDE}uniform vec4 u_color;\nin vec4 v_tint;\nout vec4 fragColor;\nvoid main() {{ fragColor = u_color * v_tint; }}\n"
    );
    let raw = crate::shader::glsl::compile_stage(&varying, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("varying multiply compiles");
    let optimized = optimize_and_verify(raw).expect("varying multiply optimizes");
    assert_eq!(optimized.reflection.trivial, None);

    let sampled = format!(
        "{UBO_PRELUDE}uniform vec4 u_color;\nuniform sampler2D u_tex;\nin vec2 v_uv;\nout vec4 fragColor;\nvoid main() {{ fragColor = texture(u_tex, v_uv) * u_color; }}\n"
    );
    let raw = crate::shader::glsl::compile_stage(&sampled, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("tinted sample compiles");
    let optimized = optimize_and_verify(raw).expect("tinted sample optimizes");
    assert_eq!(optimized.reflection.trivial, None);
}

#[test]
pub(super) fn maplibre_fill_packs_its_uniform_multiply_and_stays_a_micro_tape() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
uniform mat4 u_matrix;
void main() { gl_Position = u_matrix * vec4(aPos, 0.0, 1.0); }
"#;
    const FS: &str = r#"#version 300 es
precision highp float;
layout(std140) uniform ProjectionUBO {
  mat4 u_projection_matrix;
  vec4 u_projection_params;
};
layout(std140) uniform FrameUBO {
  vec4 u_framebuffer_size;
  vec4 u_frame_tint;
};
uniform vec4 u_color;
uniform float u_opacity;
out vec4 fragColor;
void main() { fragColor = u_color * u_opacity; }
"#;
    let prog = crate::shader::compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
    assert!(matches!(
        prog.fs.setup_ops.as_slice(),
        [Op::VecBinS {
            op: VecBinOp::Mul,
            count: 4,
            ..
        }]
    ));
    assert!(matches!(prog.fs.ops.as_slice(), [Op::ReturnVec4 { .. }]));
    assert!(
        matches!(
            crate::raster::recognize_fast_kernel(&prog, true, true),
            Some(crate::raster::NativeFragKernel::Micro(_))
        ),
        "vectorized setup ops must keep the fill on the micro-tape path"
    );
}

#[test]
pub(super) fn setup_vectorization_skips_forms_the_tape_cannot_encode() {
    const FS: &str = r#"#version 300 es
precision highp float;
uniform vec4 u_a;
uniform vec4 u_b;
out vec4 fragColor;
void main() { fragColor = min(u_a, u_b); }
"#;
    let raw = crate::shader::glsl::compile_stage(FS, ShaderStage::Fragment, GlApi::WebGl2)
        .expect("min compiles");
    let optimized = optimize_and_verify(raw).expect("min optimizes");
    assert_eq!(optimized.setup_ops.len(), 4, "{:?}", optimized.setup_ops);
    assert!(
        optimized
            .setup_ops
            .iter()
            .all(|op| matches!(op, Op::Min { .. })),
        "a vector min has no tape encoding and must stay scalar: {:?}",
        optimized.setup_ops
    );
}

#[test]
pub(super) fn rounding_an_integral_result_folds_bit_exactly() {
    let mut body = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Floor { dst: 1, src: 0 },
        Op::Trunc { dst: 2, src: 1 },
        Op::Ceil { dst: 3, src: 2 },
        Op::Mov { dst: 4, src: 3 },
        Op::Mov { dst: 5, src: 3 },
        Op::Mov { dst: 6, src: 3 },
        Op::Mov { dst: 7, src: 3 },
    ];
    body.extend(stores(4));
    let patterns: [u32; 16] = [
        0x7fc0_0000,
        0x7f80_0001,
        0xffc0_0001,
        0x8000_0000,
        0,
        0x3f00_0000,
        0xbf00_0000,
        0x7f80_0000,
        0xff80_0000,
        0x3fc0_0000,
        0xbfc0_0000,
        0x4b00_0000,
        0xcb00_0000,
        0x0000_0001,
        0x3e80_0000,
        0xbe80_0000,
    ];
    let input = Lane16::from_array(core::array::from_fn(|i| f32::from_bits(patterns[i])));
    let optimized = differential(
        frag(body, 8, Vec::new(), Vec::new()),
        &[],
        &[input],
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized
            .ops
            .iter()
            .all(|op| !matches!(op, Op::Trunc { .. } | Op::Ceil { .. })),
        "rounding an integral result should fold: {:?}",
        optimized.ops
    );

    // Negative control: truncating a raw input is not integral and must remain.
    let mut body = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Trunc { dst: 1, src: 0 },
        Op::Mov { dst: 2, src: 1 },
        Op::Mov { dst: 3, src: 1 },
        Op::Mov { dst: 4, src: 1 },
        Op::Mov { dst: 5, src: 1 },
    ];
    body.extend(stores(2));
    let optimized = differential(
        frag(body, 6, Vec::new(), Vec::new()),
        &[],
        &[input],
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Trunc { .. })),
        "truncating a non-integral input must stay: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn dead_write_sweep_drops_unread_writes_and_keeps_the_rest() {
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Add { dst: 1, a: 0, b: 6 },
        Op::StoreOutput { slot: 0, src: 1 },
        Op::Mul { dst: 2, a: 1, b: 6 },
        Op::StoreOutput { slot: 1, src: 2 },
        Op::Mov { dst: 1, src: 2 },
    ];
    let out = super::eliminate_dead_writes(ops, 8);
    assert_eq!(out.len(), 5, "the trailing dead copy should go: {out:?}");
    assert!(out.iter().all(|op| !matches!(op, Op::Mov { dst: 1, .. })));

    // A transitive dead chain drops every op whose result nothing reads.
    let chain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Mul { dst: 1, a: 0, b: 2 },
        Op::Add { dst: 3, a: 1, b: 2 },
        Op::StoreOutput { slot: 0, src: 0 },
    ];
    assert_eq!(super::eliminate_dead_writes(chain, 8).len(), 2);

    // Control flow keeps the conservative global sweep.
    let branched = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::MaskPush { cond: 0, skip: 2 },
        Op::Mov { dst: 1, src: 0 },
        Op::MaskPop,
    ];
    assert_eq!(super::eliminate_dead_writes(branched.clone(), 8), branched);

    // Masked writes preserve inactive lanes, and roots (stores, discard) stay.
    let masked = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Mov { dst: 1, src: 0 },
        Op::MaskedMov { dst: 2, src: 1 },
    ];
    assert_eq!(super::eliminate_dead_writes(masked.clone(), 8), masked);
    let stored = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::StoreOutput { slot: 0, src: 1 },
    ];
    assert_eq!(
        super::eliminate_dead_writes(stored, 8),
        vec![Op::StoreOutput { slot: 0, src: 1 }]
    );
    let discarding = vec![Op::LoadInput { dst: 0, slot: 0 }, Op::Discard];
    assert_eq!(
        super::eliminate_dead_writes(discarding, 8),
        vec![Op::Discard]
    );
}

#[test]
pub(super) fn dead_write_sweep_matches_the_raw_shader() {
    let mut body = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Add { dst: 1, a: 0, b: 5 },
        Op::Mov { dst: 2, src: 1 },
        Op::Mov { dst: 3, src: 1 },
        Op::Mov { dst: 4, src: 1 },
        Op::Mov { dst: 5, src: 1 },
        Op::Mov { dst: 6, src: 1 },
        Op::Mov { dst: 2, src: 0 },
    ];
    body.extend(stores(3));
    let optimized = differential(
        frag(body, 8, vec![(5, 0.5)], Vec::new()),
        &[],
        &varyings(),
        Lane16::all_ones(),
        None,
    );
    assert!(
        optimized.ops.len() <= 7 && !optimized.ops.iter().any(|op| matches!(op, Op::Mov { .. })),
        "the dead write into the reused register should go: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn classify_trivial_reads_load_const_and_packed_transfers() {
    let mut shader = compiled_shader(
        vec![
            Op::UniformSpan { len: 4 },
            Op::LoadConst { dst: 0, idx: 0 },
            Op::LoadConst { dst: 1, idx: 1 },
            Op::LoadConst { dst: 2, idx: 2 },
            Op::LoadConst { dst: 3, idx: 3 },
            Op::ReturnVec4 { src: 0 },
        ],
        4,
        Vec::new(),
    );
    shader.const_pool = vec![
        0.25f32.to_bits(),
        0.5f32.to_bits(),
        0.75f32.to_bits(),
        1.0f32.to_bits(),
    ];
    super::classify_trivial(&mut shader);
    assert_eq!(
        shader.reflection.trivial,
        Some(TrivialFragment::ConstantColor([
            0.25f32.to_bits(),
            0.5f32.to_bits(),
            0.75f32.to_bits(),
            1.0f32.to_bits(),
        ]))
    );

    let mut shader = compiled_shader(
        vec![
            Op::VecLoadInput {
                dst: 0,
                slot: 8,
                count: 4,
            },
            Op::VecStoreOutput {
                src: 0,
                slot: 0,
                count: 4,
            },
        ],
        4,
        Vec::new(),
    );
    super::classify_trivial(&mut shader);
    assert_eq!(
        shader.reflection.trivial,
        Some(TrivialFragment::VaryingColor { varying_slot: 8 })
    );
}

#[test]
pub(super) fn fuses_non_constant_smoothstep_edges_and_matches_vm() {
    let source = "precision highp float;
        varying float x;
        uniform float u0;
        uniform float u1;
        void main() {
            gl_FragColor = vec4(smoothstep(u0, u1, x), 0.0, 0.0, 1.0);
        }";
    let (raw, shader) = compile_frag(source);
    assert!(!raw.ops.iter().any(|op| matches!(op, Op::Smoothstep { .. })));
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. })),
        "smoothstep chain should fuse: {:?}",
        shader.ops
    );
    let inputs = vec![lanes(|i| i as f32 * 0.125 - 0.5)];
    differential(raw, &[0.1, 0.9], &inputs, Lane16::all_ones(), Some(1e-6));
}

#[test]
pub(super) fn smoothstep_fusion_rejects_changed_bounds_and_live_temps() {
    let consts = vec![(4, 0.0), (5, 1.0), (6, 2.0), (7, 3.0)];
    let base = vec![
        Op::Sub {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Mul {
            dst: 11,
            a: 10,
            b: 3,
        },
        Op::Clamp {
            dst: 12,
            x: 11,
            lo: 4,
            hi: 5,
        },
        Op::Mul {
            dst: 13,
            a: 12,
            b: 12,
        },
        Op::Mul {
            dst: 14,
            a: 6,
            b: 12,
        },
        Op::Sub {
            dst: 15,
            a: 7,
            b: 14,
        },
        Op::Mul {
            dst: 16,
            a: 13,
            b: 15,
        },
        Op::ReturnVec4 { src: 16 },
    ];
    let mut fused = compiled_shader(base.clone(), 20, consts.clone());
    super::fuse_smoothstep(&mut fused, &mut super::Scratch::default());
    assert!(fused
        .ops
        .iter()
        .any(|op| matches!(op, Op::Smoothstep { .. })));

    // Negative controls: wrong clamp bound, and an intermediate read after the chain.
    let mut wrong_bounds = compiled_shader(
        base.clone(),
        20,
        vec![(4, 0.0), (5, 2.0), (6, 2.0), (7, 3.0)],
    );
    super::fuse_smoothstep(&mut wrong_bounds, &mut super::Scratch::default());
    assert!(!wrong_bounds
        .ops
        .iter()
        .any(|op| matches!(op, Op::Smoothstep { .. })));

    let mut live = base;
    live.insert(7, Op::Mov { dst: 20, src: 13 });
    let mut live = compiled_shader(live, 24, consts);
    super::fuse_smoothstep(&mut live, &mut super::Scratch::default());
    assert!(!live
        .ops
        .iter()
        .any(|op| matches!(op, Op::Smoothstep { .. })));
}

#[test]
pub(super) fn folds_broadcast_vec_bin_and_rejects_live_lanes() {
    let mut shader = compiled_shader(
        vec![
            Op::Sub { dst: 5, a: 1, b: 2 },
            Op::Mov { dst: 6, src: 5 },
            Op::Mov { dst: 7, src: 5 },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 3,
                dst: 8,
                a: 1,
                b: 5,
            },
            Op::VecMov {
                count: 2,
                dst: 6,
                src: 8,
            },
            Op::ReturnVec4 { src: 8 },
        ],
        16,
        vec![(2, 1.0)],
    );
    super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
    assert!(shader.ops.iter().any(|op| matches!(
        op,
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 3,
            dst: 8,
            a: 1,
            s: 5
        }
    )));
    assert!(!shader.ops.iter().any(|op| matches!(op, Op::Mov { .. })));

    // Negative control: a lane read after the vector op keeps the splat moves.
    let mut live = compiled_shader(
        vec![
            Op::Sub { dst: 5, a: 1, b: 2 },
            Op::Mov { dst: 6, src: 5 },
            Op::Mov { dst: 7, src: 5 },
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 3,
                dst: 8,
                a: 1,
                b: 5,
            },
            Op::Mov { dst: 9, src: 6 },
            Op::ReturnVec4 { src: 9 },
        ],
        16,
        vec![(2, 1.0)],
    );
    super::fold_broadcast_vec_bins(&mut live, &mut super::Scratch::default());
    assert!(!live.ops.iter().any(|op| matches!(op, Op::VecBinS { .. })));
    assert_eq!(
        live.ops
            .iter()
            .filter(|op| matches!(op, Op::Mov { .. }))
            .count(),
        3
    );
}

#[test]
pub(super) fn broadcast_vec_bin_matches_vm() {
    let mut body = vec![
        Op::Sub {
            dst: 10,
            a: 7,
            b: 1,
        },
        Op::Mov { dst: 11, src: 10 },
        Op::Mov { dst: 12, src: 10 },
        Op::VecBin {
            op: VecBinOp::Mul,
            count: 3,
            dst: 13,
            a: 1,
            b: 10,
        },
        Op::Mov { dst: 16, src: 7 },
    ];
    body.extend(stores(13));
    let raw = frag(with_prologue(body), 24, vec![(7, 1.0)], Vec::new());
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized.ops.iter().any(|op| matches!(
            op,
            Op::VecBinS {
                op: VecBinOp::Mul,
                ..
            }
        )),
        "broadcast vector multiply should fold: {:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn clamp_fusion_reuses_a_shared_temp_that_dies_after_the_pair() {
    let ops = vec![
        Op::Mov { dst: 9, src: 10 },
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 10,
            a: 2,
            s: 3,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 12,
            a: 10,
            s: 4,
        },
        Op::Mov { dst: 10, src: 5 },
        Op::Mov { dst: 11, src: 5 },
        Op::ReturnVec4 { src: 12 },
    ];
    let out = super::fuse_mix_clamp(&ops, 16, &mut super::Scratch::default())
        .expect("the temp dies after the pair");
    assert!(out.iter().any(|op| matches!(
        op,
        Op::VecClampS {
            dst: 12,
            src: 2,
            lo: 3,
            hi: 4,
            count: 2
        }
    )));

    // Negative control: a read of the temp lane after the pair keeps both ops.
    let live = vec![
        Op::Mov { dst: 9, src: 10 },
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 10,
            a: 2,
            s: 3,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 12,
            a: 10,
            s: 4,
        },
        Op::Mov { dst: 20, src: 10 },
        Op::ReturnVec4 { src: 12 },
    ];
    assert!(super::fuse_mix_clamp(&live, 16, &mut super::Scratch::default()).is_none());
}

pub(super) fn ungated_smoothstep_scan(ops: &[Op]) -> bool {
    let scalar = ops.windows(7).any(|w| {
        matches!(
            (&w[0], &w[1], &w[2], &w[3], &w[4], &w[5], &w[6]),
            (
                Op::Sub { .. },
                Op::Mul { .. },
                Op::Clamp { .. },
                Op::Mul { .. },
                Op::Mul { .. },
                Op::Sub { .. },
                Op::Mul { .. }
            )
        )
    });
    let vector = ops.windows(6).any(|w| {
        matches!(
            (&w[0], &w[1], &w[2], &w[3], &w[4], &w[5]),
            (
                Op::Sub { .. },
                Op::Mul { .. },
                Op::Clamp { .. },
                Op::VecBinS {
                    op: VecBinOp::Mul,
                    count: 2,
                    ..
                },
                Op::Sub { .. },
                Op::Mul { .. }
            )
        )
    });
    scalar || vector
}

#[test]
pub(super) fn fast_gates_match_ungated_scans_and_leave_non_candidates_untouched() {
    let prefix = || {
        vec![
            Op::Sub {
                dst: 10,
                a: 1,
                b: 2,
            },
            Op::Mul {
                dst: 11,
                a: 10,
                b: 3,
            },
            Op::Clamp {
                dst: 12,
                x: 11,
                lo: 4,
                hi: 5,
            },
        ]
    };
    let scalar = {
        let mut ops = prefix();
        ops.extend([
            Op::Mul {
                dst: 13,
                a: 12,
                b: 12,
            },
            Op::Mul {
                dst: 14,
                a: 6,
                b: 12,
            },
            Op::Sub {
                dst: 15,
                a: 7,
                b: 14,
            },
            Op::Mul {
                dst: 16,
                a: 13,
                b: 15,
            },
        ]);
        ops
    };
    let vector = {
        let mut ops = prefix();
        ops.extend([
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 2,
                dst: 13,
                a: 12,
                s: 12,
            },
            Op::Sub {
                dst: 15,
                a: 7,
                b: 14,
            },
            Op::Mul {
                dst: 16,
                a: 13,
                b: 15,
            },
        ]);
        ops
    };
    let mut near = prefix();
    near.extend([
        Op::Mul {
            dst: 13,
            a: 12,
            b: 12,
        },
        Op::Mul {
            dst: 14,
            a: 6,
            b: 12,
        },
        Op::Sub {
            dst: 15,
            a: 7,
            b: 14,
        },
        Op::Mov { dst: 16, src: 13 },
    ]);
    let no_clamp = vec![
        Op::Sub {
            dst: 10,
            a: 1,
            b: 2,
        },
        Op::Mul {
            dst: 11,
            a: 10,
            b: 3,
        },
        Op::Min {
            dst: 12,
            a: 11,
            b: 4,
        },
        Op::Mul {
            dst: 13,
            a: 12,
            b: 12,
        },
        Op::Mul {
            dst: 14,
            a: 6,
            b: 12,
        },
        Op::Sub {
            dst: 15,
            a: 7,
            b: 14,
        },
        Op::Mul {
            dst: 16,
            a: 13,
            b: 15,
        },
    ];
    for ops in [&scalar, &vector, &near, &no_clamp] {
        assert_eq!(
            super::has_smoothstep_candidate(ops),
            ungated_smoothstep_scan(ops),
            "{ops:?}"
        );
    }
    assert!(super::has_smoothstep_candidate(&scalar));
    assert!(super::has_smoothstep_candidate(&vector));
    assert!(!super::has_smoothstep_candidate(&near));

    // A near-miss with a `Clamp` takes the fast skip and keeps the stream identical.
    let mut shader = compiled_shader(near, 20, vec![(4, 0.0), (5, 1.0)]);
    let before = shader.ops.clone();
    super::fuse_smoothstep(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.ops, before);
}

#[test]
pub(super) fn fast_gates_skip_mix_clamp_and_broadcast_non_candidates() {
    // `VecBinS` exists, but no adjacent Max/Min pair shares the temp.
    let ops = vec![
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 10,
            a: 2,
            s: 3,
        },
        Op::Mov { dst: 11, src: 10 },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 12,
            a: 10,
            s: 4,
        },
        Op::ReturnVec4 { src: 12 },
    ];
    assert!(super::fuse_mix_clamp(&ops, 16, &mut super::Scratch::default()).is_none());

    // A splat `Mov` not feeding a matching `VecBin` keeps the stream untouched.
    let ops = vec![
        Op::Mov { dst: 6, src: 5 },
        Op::Mov { dst: 7, src: 5 },
        Op::Sub { dst: 8, a: 1, b: 2 },
        Op::ReturnVec4 { src: 8 },
    ];
    let mut shader = compiled_shader(ops.clone(), 16, Vec::new());
    super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.ops, ops);

    // A splat chain with the wrong `VecBin` lane count also skips without edits.
    let ops = vec![
        Op::Mov { dst: 6, src: 5 },
        Op::Mov { dst: 7, src: 5 },
        Op::VecBin {
            op: VecBinOp::Mul,
            count: 2,
            dst: 8,
            a: 1,
            b: 5,
        },
        Op::ReturnVec4 { src: 8 },
    ];
    let mut shader = compiled_shader(ops.clone(), 16, Vec::new());
    super::fold_broadcast_vec_bins(&mut shader, &mut super::Scratch::default());
    assert_eq!(shader.ops, ops);
}

#[test]
pub(super) fn folds_abs_of_a_non_negative_bit_mask_and_keeps_signed_masks() {
    let out = fold_ops(
        vec![
            Op::BitBin {
                op: BitOp::And,
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Abs { dst: 11, src: 10 },
        ],
        vec![(5, 255.0)],
    );
    assert_eq!(out[1], Op::Mov { dst: 11, src: 10 });

    let out = fold_ops(
        vec![
            Op::BitBin {
                op: BitOp::And,
                dst: 10,
                a: 1,
                b: 5,
            },
            Op::Abs { dst: 11, src: 10 },
        ],
        vec![(5, f32::from_bits(0x8000_0000))],
    );
    assert!(matches!(out[1], Op::Abs { dst: 11, src: 10 }), "{out:?}");
}

#[test]
pub(super) fn clamp_fusion_proves_temp_dead_across_control_flow() {
    let _reads = vec![2u32; 64];
    let ops = vec![
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 60,
            a: 20,
            s: 22,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 30,
            a: 60,
            s: 23,
        },
        Op::MaskElse { skip: 4 },
        Op::Add {
            dst: 70,
            a: 1,
            b: 2,
        },
        Op::Add {
            dst: 71,
            a: 1,
            b: 2,
        },
    ];
    let out = super::fuse_mix_clamp(&ops, 64, &mut super::Scratch::default())
        .expect("the temp is dead after the branch");
    assert!(
        matches!(
            out[0],
            Op::VecClampS {
                dst: 30,
                src: 20,
                lo: 22,
                hi: 23,
                count: 2
            }
        ),
        "{out:?}"
    );

    // A read of the temp after the branch keeps the pair scalar.
    let mut live = ops.clone();
    live[3] = Op::Add {
        dst: 70,
        a: 60,
        b: 1,
    };
    assert!(
        super::fuse_mix_clamp(&live, 64, &mut super::Scratch::default()).is_none(),
        "a later read must block fusion"
    );
}

#[test]
pub(super) fn clamp_fusion_allows_a_lower_destination_overlap() {
    let reads = vec![1u32; 64];
    let pair = vec![
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 60,
            a: 56,
            s: 22,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 55,
            a: 60,
            s: 23,
        },
    ];
    let out = super::fuse_mix_clamp(&pair, 64, &mut super::Scratch::default())
        .expect("dst below src reads before it writes");
    assert!(
        matches!(
            out.as_slice(),
            [Op::VecClampS {
                dst: 55,
                src: 56,
                lo: 22,
                hi: 23,
                count: 2
            }]
        ),
        "{out:?}"
    );

    // A higher destination would overwrite an unread source lane.
    let clobber = [
        Op::VecBinS {
            op: VecBinOp::Max,
            count: 2,
            dst: 60,
            a: 56,
            s: 22,
        },
        Op::VecBinS {
            op: VecBinOp::Min,
            count: 2,
            dst: 57,
            a: 60,
            s: 23,
        },
    ];
    assert_eq!(super::fuse_mix_pair(clobber[0], clobber[1], &reads), None);
}

#[test]
pub(super) fn scalar_mul_sub_fuses_with_negated_invariants() {
    let raw = frag(
        with_prologue({
            let mut body = vec![
                Op::Mul { dst: 5, a: 1, b: 6 },
                Op::Sub { dst: 7, a: 8, b: 5 },
                Op::Mov { dst: 20, src: 7 },
                Op::Mov { dst: 21, src: 7 },
                Op::Mov { dst: 22, src: 7 },
                Op::Mov { dst: 23, src: 7 },
            ];
            body.extend(stores(20));
            body
        }),
        24,
        vec![(6, 2.0), (8, 1.0)],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-6));
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::MulAdd { .. })),
        "{:?}",
        optimized.ops
    );

    // A setup output is negated once in setup and fused into the body.
    let mut shader = compiled_shader(
        vec![
            Op::Mul { dst: 5, a: 9, b: 1 },
            Op::Sub { dst: 7, a: 8, b: 5 },
        ],
        32,
        vec![(8, 1.0), (6, 3.0)],
    );
    shader.setup_ops.push(Op::Mov { dst: 9, src: 6 });
    super::fuse_scalar_fmsub_sites(&mut shader);
    assert!(
        shader
            .setup_ops
            .iter()
            .any(|op| matches!(op, Op::Neg { src: 9, .. })),
        "{:?}",
        shader.setup_ops
    );
    assert!(
        matches!(shader.ops.as_slice(), [Op::MulAdd { dst: 7, .. }]),
        "{:?}",
        shader.ops
    );

    // Both factors varying: nothing can be negated at draw level.
    let mut varying = compiled_shader(
        vec![
            Op::Mul { dst: 5, a: 1, b: 2 },
            Op::Sub { dst: 7, a: 8, b: 5 },
        ],
        32,
        vec![(8, 1.0)],
    );
    let before = varying.ops.clone();
    super::fuse_scalar_fmsub_sites(&mut varying);
    assert_eq!(varying.ops, before);

    // A live product after the subtract keeps the pair.
    let mut live = compiled_shader(
        vec![
            Op::Mul { dst: 5, a: 1, b: 6 },
            Op::Sub { dst: 7, a: 8, b: 5 },
            Op::Add { dst: 9, a: 5, b: 8 },
        ],
        32,
        vec![(6, 2.0), (8, 1.0)],
    );
    let before = live.ops.clone();
    super::fuse_scalar_fmsub_sites(&mut live);
    assert_eq!(live.ops, before);
}

#[test]
pub(super) fn smoothstep_tail_stays_intact_under_scalar_fmsub() {
    let fs = "precision highp float;
        varying float x;
        void main() {
            gl_FragColor = vec4(smoothstep(0.1, 0.9, x), 0.0, 0.0, 1.0);
        }";
    let (raw, optimized) = compile_frag(fs);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. })),
        "{:?}",
        optimized.ops
    );
    differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-5));
}

#[test]
pub(super) fn dot3_add_chain_fuses_and_matches_vm() {
    let first = Op::MulAdd {
        dst: 10,
        a: 1,
        b: 1,
        c: 4,
    };
    let second = Op::MulAdd {
        dst: 11,
        a: 2,
        b: 2,
        c: 10,
    };
    let third = Op::MulAdd {
        dst: 12,
        a: 3,
        b: 3,
        c: 11,
    };
    let use_count = super::count_reads(&[first, second, third], 32);
    let [dot, add] =
        super::try_fuse_dot3_add(first, second, third, &use_count).expect("contiguous chain");
    assert!(matches!(
        dot,
        Op::Dot3 {
            dst: 12,
            a: 1,
            b: 1
        }
    ));
    assert!(matches!(
        add,
        Op::Add {
            dst: 12,
            a: 12,
            b: 4
        }
    ));

    let shared = [first, second, third, Op::Mov { dst: 30, src: 10 }];
    let shared_count = super::count_reads(&shared, 32);
    assert!(super::try_fuse_dot3_add(shared[0], shared[1], shared[2], &shared_count).is_none());

    let gapped = Op::MulAdd {
        dst: 11,
        a: 4,
        b: 4,
        c: 10,
    };
    assert!(super::try_fuse_dot3_add(first, gapped, third, &use_count).is_none());

    let aliased = Op::MulAdd {
        dst: 4,
        a: 3,
        b: 3,
        c: 11,
    };
    assert!(super::try_fuse_dot3_add(first, second, aliased, &use_count).is_none());

    let raw = frag(
        with_prologue({
            let mut body = vec![
                first,
                second,
                third,
                Op::Mov { dst: 20, src: 12 },
                Op::Mov { dst: 21, src: 12 },
                Op::Mov { dst: 22, src: 12 },
                Op::Mov { dst: 23, src: 12 },
            ];
            body.extend(stores(20));
            body
        }),
        24,
        Vec::new(),
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), Some(1e-6));
    assert!(
        optimized.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })),
        "{:?}",
        optimized.ops
    );
}

#[test]
pub(super) fn vectorizes_mul_add_with_two_ranges_and_shared_addend() {
    let run = vec![
        Op::MulAdd {
            dst: 10,
            a: 1,
            b: 5,
            c: 9,
        },
        Op::MulAdd {
            dst: 11,
            a: 2,
            b: 6,
            c: 9,
        },
        Op::MulAdd {
            dst: 12,
            a: 3,
            b: 7,
            c: 9,
        },
    ];
    let out = super::vectorize_shared_mul_add(&run, 3, 3).expect("two ranges pack");
    assert!(
        matches!(
            out[0],
            Op::VecBin {
                op: VecBinOp::Mul,
                count: 3,
                dst: 10,
                a: 1,
                b: 5
            }
        ),
        "{out:?}"
    );
    assert!(
        matches!(
            out[1],
            Op::VecBinS {
                op: VecBinOp::Add,
                count: 3,
                dst: 10,
                a: 10,
                s: 9
            }
        ),
        "{out:?}"
    );

    // Two lanes do not shrink, so the pair stays scalar `MulAdd`s.
    assert_eq!(super::vectorize_shared_mul_add(&run[..2], 2, 2), None);

    let varying_c = vec![
        Op::MulAdd {
            dst: 10,
            a: 1,
            b: 5,
            c: 9,
        },
        Op::MulAdd {
            dst: 11,
            a: 2,
            b: 6,
            c: 10,
        },
        Op::MulAdd {
            dst: 12,
            a: 3,
            b: 7,
            c: 9,
        },
    ];
    assert_eq!(super::vectorize_shared_mul_add(&varying_c, 3, 3), None);

    let clobber = vec![
        Op::MulAdd {
            dst: 10,
            a: 1,
            b: 9,
            c: 8,
        },
        Op::MulAdd {
            dst: 11,
            a: 2,
            b: 10,
            c: 8,
        },
        Op::MulAdd {
            dst: 12,
            a: 3,
            b: 11,
            c: 8,
        },
    ];
    assert_eq!(super::vectorize_shared_mul_add(&clobber, 3, 3), None);
}

#[test]
pub(super) fn neg_fusion_absorbs_local_uses_and_rejects_unsafe_cases() {
    let mut add_sub = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Add {
                dst: 10,
                a: 2,
                b: 5,
            },
            Op::Sub {
                dst: 11,
                a: 3,
                b: 5,
            },
            Op::Add {
                dst: 12,
                a: 5,
                b: 4,
            },
        ],
        32,
        Vec::new(),
    );
    super::fuse_neg_uses(&mut add_sub);
    assert_eq!(
        add_sub.ops,
        vec![
            Op::Sub {
                dst: 10,
                a: 2,
                b: 1
            },
            Op::Add {
                dst: 11,
                a: 3,
                b: 1
            },
            Op::Sub {
                dst: 12,
                a: 4,
                b: 1
            },
        ]
    );

    let mut mul = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Mul {
                dst: 10,
                a: 5,
                b: 6,
            },
        ],
        32,
        vec![(6, 2.0)],
    );
    super::fuse_neg_uses(&mut mul);
    assert!(
        matches!(
            mul.ops.as_slice(),
            [Op::Mul { dst: 10, a: 1, b }] if mul
                .const_inits
                .iter()
                .any(|&(r, v)| r == *b && v.to_bits() == (-2.0f32).to_bits())
        ),
        "{:?}",
        mul.ops
    );

    let mut div = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Div {
                dst: 10,
                a: 6,
                b: 5,
            },
        ],
        32,
        vec![(6, 1.0)],
    );
    super::fuse_neg_uses(&mut div);
    assert!(
        matches!(
            div.ops.as_slice(),
            [Op::Div { dst: 10, a, b: 1 }] if div
                .const_inits
                .iter()
                .any(|&(r, v)| r == *a && v.to_bits() == (-1.0f32).to_bits())
        ),
        "{:?}",
        div.ops
    );

    // The source changing between the negation and its use blocks absorption.
    let mut overwritten = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Mov { dst: 1, src: 2 },
            Op::Add {
                dst: 10,
                a: 3,
                b: 5,
            },
        ],
        32,
        Vec::new(),
    );
    let before = overwritten.ops.clone();
    super::fuse_neg_uses(&mut overwritten);
    assert_eq!(overwritten.ops, before);

    // A read in a later block keeps the negation.
    let mut later = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Add {
                dst: 10,
                a: 2,
                b: 5,
            },
            Op::MaskPop,
            Op::Add {
                dst: 11,
                a: 3,
                b: 5,
            },
        ],
        32,
        Vec::new(),
    );
    let before = later.ops.clone();
    super::fuse_neg_uses(&mut later);
    assert_eq!(later.ops, before);

    // An unsupported consumer, or a varying multiplier, also keeps it.
    let mut maxed = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Max {
                dst: 10,
                a: 5,
                b: 2,
            },
        ],
        32,
        Vec::new(),
    );
    let before = maxed.ops.clone();
    super::fuse_neg_uses(&mut maxed);
    assert_eq!(maxed.ops, before);

    let mut varying_mul = compiled_shader(
        vec![
            Op::Neg { dst: 5, src: 1 },
            Op::Mul {
                dst: 10,
                a: 5,
                b: 2,
            },
        ],
        32,
        Vec::new(),
    );
    let before = varying_mul.ops.clone();
    super::fuse_neg_uses(&mut varying_mul);
    assert_eq!(varying_mul.ops, before);
}

fn fold_int_ops(ops: Vec<Op>, consts: Vec<(u16, u32)>) -> (Vec<Op>, Vec<(u16, f32)>) {
    let consts = consts
        .into_iter()
        .map(|(r, bits)| (r, f32::from_bits(bits)))
        .collect();
    let mut shader = compiled_shader(ops, 32, consts);
    super::fold_constants(&mut shader, &mut super::Scratch::default());
    (shader.ops, shader.const_inits)
}

fn folded_int_bits(ops: Vec<Op>, consts: Vec<(u16, u32)>) -> u32 {
    let (out, inits) = fold_int_ops(ops, consts);
    let [Op::Mov { dst, src }] = out.as_slice() else {
        panic!("expected folded Move, got {out:?}");
    };
    assert_eq!(*dst, 10);
    inits
        .iter()
        .find(|&&(r, _)| r == *src)
        .unwrap_or_else(|| panic!("missing constant for src {src}"))
        .1
        .to_bits()
}

#[test]
pub(super) fn folds_int_bin_constants_with_raw_bits() {
    let cases = [
        (IntBinOp::Add, 0x7fff_ffff, 1, 0x8000_0000),
        (IntBinOp::Add, 0x7fff_ffff, 0, 0x7fff_ffff),
        (IntBinOp::Sub, 0x8000_0000, 1, 0x7fff_ffff),
        (IntBinOp::Mul, 0x0001_0000, 0x0001_0000, 0),
        (IntBinOp::DivS, 0xffff_fff9, 2, 0xffff_fffd),
        (IntBinOp::DivS, 0x8000_0000, 0xffff_ffff, 0x8000_0000),
        (IntBinOp::DivS, 7, 0, 0),
        (IntBinOp::DivU, 0xffff_ffff, 2, 0x7fff_ffff),
        (IntBinOp::DivU, 7, 0, 0),
        (IntBinOp::RemS, 0xffff_fff9, 2, 0xffff_ffff),
        (IntBinOp::RemS, 0x8000_0000, 0xffff_ffff, 0),
        (IntBinOp::RemS, 7, 0, 0),
        (IntBinOp::RemU, 0xffff_ffff, 10, 5),
        (IntBinOp::RemU, 7, 0, 0),
        (IntBinOp::MinS, 0x8000_0000, 0x7fff_ffff, 0x8000_0000),
        (IntBinOp::MaxS, 0x8000_0000, 0x7fff_ffff, 0x7fff_ffff),
        (IntBinOp::MinU, 0x8000_0000, 0x7fff_ffff, 0x7fff_ffff),
        (IntBinOp::MaxU, 0x8000_0000, 0x7fff_ffff, 0x8000_0000),
        (IntBinOp::Eq, 5, 5, u32::MAX),
        (IntBinOp::Eq, 5, 6, 0),
        (IntBinOp::Ne, 5, 6, u32::MAX),
        (IntBinOp::Ne, 5, 5, 0),
        (IntBinOp::LtS, 0x8000_0000, 0x7fff_ffff, u32::MAX),
        (IntBinOp::LtU, 0x8000_0000, 0x7fff_ffff, 0),
        (IntBinOp::LeS, 5, 5, u32::MAX),
        (IntBinOp::LeU, 6, 5, 0),
        (IntBinOp::GtS, 0x7fff_ffff, 0x8000_0000, u32::MAX),
        (IntBinOp::GtU, 0x8000_0000, 0x7fff_ffff, u32::MAX),
        (IntBinOp::GeS, 5, 6, 0),
        (IntBinOp::GeU, 5, 5, u32::MAX),
    ];
    for (op, x, y, want) in cases {
        let bits = folded_int_bits(
            vec![Op::IntBin {
                dst: 10,
                op,
                a: 1,
                b: 2,
            }],
            vec![(1, x), (2, y)],
        );
        assert_eq!(bits, want, "{op:?}({x:#x}, {y:#x})");
    }
}

#[test]
pub(super) fn folds_int_un_constants_with_raw_bits() {
    let cases = [
        (IntUnOp::Neg, 0x8000_0000, 0x8000_0000),
        (IntUnOp::Neg, 0xffff_fffb, 5),
        (IntUnOp::AbsS, 0x8000_0000, 0x8000_0000),
        (IntUnOp::AbsS, 0xffff_fffb, 5),
        (IntUnOp::SignS, 0, 0),
        (IntUnOp::SignS, 1, 1),
        (IntUnOp::SignS, 0xffff_ffff, 0xffff_ffff),
        (IntUnOp::SignS, 0x8000_0000, 0xffff_ffff),
        (IntUnOp::BitNot, 0x0f0f_0f0f, 0xf0f0_f0f0),
        (IntUnOp::IntToFloat, 0xffff_fff9, (-7.0f32).to_bits()),
        (
            IntUnOp::UintToFloat,
            0xffff_ffff,
            (u32::MAX as f32).to_bits(),
        ),
        (IntUnOp::FloatToInt, 3.9f32.to_bits(), 3),
        (IntUnOp::FloatToInt, (-3.9f32).to_bits(), (-3i32) as u32),
        (IntUnOp::FloatToInt, f32::NAN.to_bits(), 0),
        (IntUnOp::FloatToUint, 3.9f32.to_bits(), 3),
        (IntUnOp::FloatToUint, (-1.0f32).to_bits(), 0),
        (IntUnOp::FloatToUint, 4294967296.0f32.to_bits(), u32::MAX),
        (IntUnOp::IntToBool, 0, 0),
        (IntUnOp::IntToBool, 0x8000_0000, u32::MAX),
        (IntUnOp::BoolToInt, 0, 0),
        (IntUnOp::BoolToInt, 0x8000_0000, 1),
    ];
    for (op, x, want) in cases {
        let bits = folded_int_bits(
            vec![Op::IntUn {
                dst: 10,
                op,
                src: 1,
            }],
            vec![(1, x)],
        );
        assert_eq!(bits, want, "{op:?}({x:#x})");
    }
}

#[test]
pub(super) fn int_ops_leave_non_constant_operands_alone() {
    let (out, _) = fold_int_ops(
        vec![
            Op::IntBin {
                dst: 10,
                op: IntBinOp::Add,
                a: 1,
                b: 2,
            },
            Op::IntUn {
                dst: 11,
                op: IntUnOp::Neg,
                src: 3,
            },
        ],
        vec![(1, 7)],
    );
    assert!(matches!(out[0], Op::IntBin { .. }), "{out:?}");
    assert!(matches!(out[1], Op::IntUn { .. }), "{out:?}");
}

#[test]
pub(super) fn cse_distinguishes_int_subops_and_commutes_add() {
    let mut ops = vec![
        Op::IntBin {
            dst: 10,
            op: IntBinOp::Add,
            a: 1,
            b: 2,
        },
        Op::IntBin {
            dst: 11,
            op: IntBinOp::Add,
            a: 2,
            b: 1,
        },
        Op::IntBin {
            dst: 12,
            op: IntBinOp::Sub,
            a: 1,
            b: 2,
        },
        Op::IntBin {
            dst: 13,
            op: IntBinOp::Sub,
            a: 2,
            b: 1,
        },
        Op::IntBin {
            dst: 14,
            op: IntBinOp::DivS,
            a: 3,
            b: 4,
        },
        Op::IntBin {
            dst: 15,
            op: IntBinOp::DivU,
            a: 3,
            b: 4,
        },
        Op::IntUn {
            dst: 16,
            op: IntUnOp::Neg,
            src: 5,
        },
        Op::IntUn {
            dst: 17,
            op: IntUnOp::Neg,
            src: 5,
        },
        Op::IntUn {
            dst: 18,
            op: IntUnOp::BitNot,
            src: 5,
        },
    ];
    let changed = super::eliminate_common_subexprs(&mut ops, 32, &mut super::Scratch::default());
    assert!(changed);
    assert_eq!(ops[1], Op::Mov { dst: 11, src: 10 });
    assert!(
        matches!(
            ops[3],
            Op::IntBin {
                op: IntBinOp::Sub,
                dst: 13,
                ..
            }
        ),
        "{:?}",
        ops[3]
    );
    assert!(
        matches!(
            ops[5],
            Op::IntBin {
                op: IntBinOp::DivU,
                dst: 15,
                ..
            }
        ),
        "{:?}",
        ops[5]
    );
    assert_eq!(ops[7], Op::Mov { dst: 17, src: 16 });
    assert!(
        matches!(
            ops[8],
            Op::IntUn {
                op: IntUnOp::BitNot,
                dst: 18,
                ..
            }
        ),
        "{:?}",
        ops[8]
    );
}

#[test]
pub(super) fn int_ops_survive_the_optimizer_with_raw_bits() {
    let mut body = vec![
        Op::IntBin {
            dst: 10,
            op: IntBinOp::Add,
            a: 1,
            b: 5,
        },
        Op::IntUn {
            dst: 11,
            op: IntUnOp::BitNot,
            src: 10,
        },
        Op::IntBin {
            dst: 12,
            op: IntBinOp::DivS,
            a: 11,
            b: 6,
        },
        Op::Mov { dst: 20, src: 11 },
        Op::Mov { dst: 21, src: 10 },
        Op::Mov { dst: 22, src: 12 },
        Op::Mov { dst: 23, src: 1 },
    ];
    body.extend(stores(20));
    let raw = frag(
        with_prologue(body),
        24,
        vec![(5, f32::from_bits(0x7fff_ffff)), (6, f32::from_bits(3))],
        Vec::new(),
    );
    let optimized = differential(raw, &[], &varyings(), Lane16::all_ones(), None);
    assert!(
        optimized
            .ops
            .iter()
            .any(|op| matches!(op, Op::IntBin { .. } | Op::IntUn { .. })),
        "{:?}",
        optimized.ops
    );
}
