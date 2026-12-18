// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
fn fast_dot3_helpers_match_the_scalar_reference() {
    // NaN and repeated candidates make the tie rule observable; `best.max(dot)` must
    // choose exactly what the select it replaced chose.
    let inputs_for = |count: u8| -> Vec<Lane16> {
        (0..i32::from(3 * u16::from(count) + 3))
            .map(|r| {
                lanes(move |i| {
                    if (i + r as usize).is_multiple_of(11) {
                        f32::NAN
                    } else if (i + r as usize).is_multiple_of(17) {
                        -0.0
                    } else {
                        ((i as i32 * 7 + r * 5) % 13) as f32 * 0.5 - 3.0
                    }
                })
            })
            .collect()
    };
    let masks = [
        Lane16::all_ones(),
        lanes(|i| i as f32).lt(Lane16::splat_f32(7.0)),
        Lane16::zero(),
    ];
    for count in 1..=8u8 {
        let inputs = inputs_for(count);
        let n = inputs.len() as u16;
        for &active in &masks {
            for &is_min in &[false, true] {
                let mut ops: Vec<Op> = (0..n).map(|r| Op::LoadInput { dst: r, slot: r }).collect();
                ops.push(Op::ReduceDot3 {
                    dst: 40,
                    dir: 0,
                    base: 3,
                    count,
                    is_min,
                });
                let (fast, slow) = run_ops_both(&ops, &inputs, active);
                assert_eq!(bits(fast[40]), bits(slow[40]), "count={count} min={is_min}");
                let want = reduce_reference(&inputs, 3, count, is_min, active);
                assert_eq!(
                    bits(fast[40]),
                    bits(want),
                    "scalar count={count} min={is_min}"
                );
            }
            let mut ops: Vec<Op> = (0..n).map(|r| Op::LoadInput { dst: r, slot: r }).collect();
            ops.push(Op::ArgDot3 {
                dst: 40,
                dir: 0,
                base: 3,
                score: u16::MAX,
                count,
                cmp: CmpOp::Gt,
            });
            let (fast, slow) = run_ops_both(&ops, &inputs, active);
            for c in 0..3usize {
                assert_eq!(
                    bits(fast[40 + c]),
                    bits(slow[40 + c]),
                    "count={count} c={c}"
                );
                let want = arg_reference(&inputs, 3, count, active, c);
                assert_eq!(bits(fast[40 + c]), bits(want), "scalar count={count} c={c}");
            }
        }
    }

    // Equal candidate blocks: a strict `>` keeps the first, so the result is the base.
    let base = lanes(|i| (i % 5) as f32 + 1.0);
    let dirs = [
        lanes(|i| i as f32 - 7.0),
        lanes(|i| 2.0 - i as f32),
        lanes(|i| (i % 3) as f32),
    ];
    let mut tie: Vec<Lane16> = dirs.to_vec();
    tie.extend(core::iter::repeat_n(base, 12));
    let mut ops: Vec<Op> = (0..15u16)
        .map(|r| Op::LoadInput { dst: r, slot: r })
        .collect();
    ops.push(Op::ArgDot3 {
        dst: 40,
        dir: 0,
        base: 3,
        score: u16::MAX,
        count: 4,
        cmp: CmpOp::Gt,
    });
    let (fast, _) = run_ops_both(&ops, &tie, Lane16::all_ones());
    for c in 0..3usize {
        assert_eq!(
            bits(fast[40 + c]),
            bits(base),
            "tie keeps the first candidate"
        );
    }
}

#[test]
fn masked_alu_and_vec_un_match_lane_helpers() {
    // Cold-helper coverage: masked writes keep inactive lanes and `VecUn` maps every lane.
    let ops = vec![
        Op::MaskedSub {
            dst: 10,
            a: 0,
            b: 1,
        },
        Op::MaskedMul {
            dst: 11,
            a: 1,
            b: 2,
        },
        Op::MaskedMulAdd {
            dst: 12,
            a: 0,
            b: 1,
            c: 2,
        },
        Op::VecMaskedFmaddS {
            count: 3,
            dst: 20,
            a: 0,
            s: 2,
            c: 3,
        },
        Op::VecUn {
            op: VecUnOp::Neg,
            count: 3,
            dst: 30,
            src: 0,
        },
        Op::VecUn {
            op: VecUnOp::Abs,
            count: 2,
            dst: 33,
            src: 4,
        },
        Op::VecUn {
            op: VecUnOp::Sqrt,
            count: 1,
            dst: 35,
            src: 5,
        },
        Op::VecUn {
            op: VecUnOp::Floor,
            count: 1,
            dst: 36,
            src: 6,
        },
        Op::VecUn {
            op: VecUnOp::Fract,
            count: 1,
            dst: 37,
            src: 7,
        },
    ];
    let mut ops = ops;
    let sources = [10u16, 11, 12, 20, 21, 22, 30, 31, 32, 33, 34, 35, 36, 37];
    for (slot, src) in (0u16..).zip(sources) {
        ops.push(Op::StoreOutput { slot, src });
    }
    let consts = vec![
        (0, 2.0),
        (1, 3.0),
        (2, 0.5),
        (3, 4.0),
        (4, -1.5),
        (5, 9.0),
        (6, 7.0),
        (7, 0.25),
        (10, 100.0),
        (11, 200.0),
        (12, 300.0),
        (20, 400.0),
        (21, 500.0),
        (22, 600.0),
    ];
    let first = Lane16([
        Lane4::mask_from_bools([true, true, true, false]),
        Lane4::mask_from_bools([false, true, false, false]),
        Lane4::mask_from_bools([false, true, false, false]),
        Lane4::mask_from_bools([false, false, false, true]),
    ]);
    let second = Lane16::all_ones().andnot(first);
    let stores: Vec<Op> = ops
        .iter()
        .copied()
        .filter(|op| matches!(op, Op::StoreOutput { .. }))
        .collect();
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    let masked = shader(ops, 32, consts);
    vm.init_draw(&masked, &[], &NullSampler);
    vm.exec_fragment(
        &masked,
        &[],
        &NullSampler,
        &builtins(),
        &[],
        first,
        &mut outputs,
    );
    // A second batch reads the registers the first one left, so the lanes the masked ops
    // skipped still hold their constants.
    let stores = shader(stores, 32, Vec::new());
    vm.exec_fragment(
        &stores,
        &[],
        &NullSampler,
        &builtins(),
        &[],
        second,
        &mut outputs,
    );
    let computed = [-1.0f32, 1.5, 6.5, 5.0, 0.0, 9.25];
    let kept = [100.0f32, 200.0, 300.0, 400.0, 500.0, 600.0];
    let first_bits = bits(first);
    for (slot, (value, old)) in computed.iter().zip(kept).enumerate() {
        let got = out_slot(&outputs, slot).to_array();
        for lane in 0..16usize {
            let expected = if first_bits[lane] != 0 { *value } else { old };
            assert_eq!(got[lane], expected, "slot {slot} lane {lane}");
        }
    }
    let unmasked = [-2.0f32, -3.0, -0.5, 1.5, 9.0, 3.0, 7.0, 0.25];
    for (i, value) in unmasked.iter().enumerate() {
        let got = out_slot(&outputs, 6 + i).to_array();
        for (lane, actual) in got.iter().enumerate() {
            assert_eq!(*actual, *value, "slot {} lane {lane}", 6 + i);
        }
    }
}

#[test]
fn vec_un_transcendentals_skip_dead_quads() {
    // Dead quads keep their previous register value instead of paying for the transcendental.
    let active = Lane16([
        Lane4::mask_from_bools([true, true, true, false]),
        Lane4::zero(),
        Lane4::all_ones(),
        Lane4::zero(),
    ]);
    let mut regs = [Lane16::zero(); 4];
    regs[0] = Lane16::splat_f32(0.5);
    regs[1] = Lane16::splat_f32(7.0);
    regs[2] = Lane16::splat_f32(9.0);
    super::super::exec_vec_un_math(&mut SliceRegs(&mut regs), VecUnOp::Sin, 1, 1, 0, &active);
    super::super::exec_vec_un_math(&mut SliceRegs(&mut regs), VecUnOp::Exp, 1, 2, 0, &active);
    let sin = regs[1].to_array();
    let exp = regs[2].to_array();
    let want_sin = Lane4::splat_f32(0.5).sin().to_f32s()[0].to_bits();
    let want_exp = Lane4::splat_f32(0.5).exp().to_f32s()[0].to_bits();
    let active_bits = bits(active);
    for q in 0..4usize {
        let live_quad = (0..4).any(|l| active_bits[q * 4 + l] != 0);
        for l in 0..4usize {
            let lane = q * 4 + l;
            if live_quad {
                assert_eq!(sin[lane].to_bits(), want_sin, "sin lane {lane}");
                assert_eq!(exp[lane].to_bits(), want_exp, "exp lane {lane}");
            } else {
                assert_eq!(sin[lane], 7.0, "sin dead lane {lane}");
                assert_eq!(exp[lane], 9.0, "exp dead lane {lane}");
            }
        }
    }
}

#[test]
fn vec_bin_sub_r_and_step_are_alias_and_mask_exact() {
    // `SubR` is `s - x` and `Step` is `x >= edge ? 1 : 0`; both must hold when `dst` aliases
    // the source range and when only part of the lanes are active (these ops are unmasked).
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
    let edge = lanes(|i| [1.0, -1.0, f32::NAN, 0.5][i % 4]);
    let step_want = [0.0f32, 1.0, 0.0, 1.0];
    for active in [Lane16::all_ones(), partial] {
        let mut initial = [Lane16::zero(); FAST_REG_CAP];
        initial[1] = Lane16::splat_f32(10.0);
        initial[2] = lanes(|i| [-2.0, 3.5, -0.25, 4.0][i % 4]);
        let op = Op::VecBinS {
            op: VecBinOp::SubR,
            count: 3,
            dst: 2,
            a: 2,
            s: 1,
        };
        let (fast, slow) = run_both(op, &initial, active);
        for (fast, slow) in fast.iter().zip(&slow) {
            assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
        }
        let got = fast[2].to_array();
        assert_eq!(got[..4], [12.0, 6.5, 10.25, 6.0], "{op:?}");

        initial[3] = edge;
        initial[6] = Lane16::splat_f32(0.5);
        let op = Op::VecBin {
            op: VecBinOp::Step,
            count: 3,
            dst: 3,
            a: 3,
            b: 6,
        };
        let (fast, slow) = run_both(op, &initial, active);
        for (fast, slow) in fast.iter().zip(&slow) {
            assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
        }
        let got = fast[3].to_array();
        assert_eq!(got[..4], step_want, "{op:?}");

        initial[1] = Lane16::splat_f32(0.5);
        let op = Op::VecBinS {
            op: VecBinOp::Step,
            count: 3,
            dst: 3,
            a: 3,
            s: 1,
        };
        let (fast, slow) = run_both(op, &initial, active);
        for (fast, slow) in fast.iter().zip(&slow) {
            assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
        }
        let got = fast[3].to_array();
        assert_eq!(got[..4], step_want, "{op:?}");
    }
}

#[test]
fn vec_un_math_matches_lane_math_under_partial_masks() {
    // Every heavy `VecUn` updates each live quad from its own `Lane4` and leaves a dead quad
    // at its previous value, whatever the active mask.
    let masks = [
        Lane16::all_ones(),
        Lane16([
            Lane4::mask_from_bools([true, true, true, false]),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::mask_from_bools([false, true, false, true]),
        ]),
    ];
    let src = lanes(|i| 0.125 * (i as f32 + 1.0));
    for op in [VecUnOp::Sin, VecUnOp::Cos, VecUnOp::Exp, VecUnOp::Exp2] {
        for active in masks {
            let mut regs = [Lane16::zero(); 4];
            regs[0] = src;
            regs[1] = Lane16::splat_f32(-3.0);
            super::super::exec_vec_un_math(&mut SliceRegs(&mut regs), op, 1, 1, 0, &active);
            let got = regs[1].to_array();
            let active_bits = bits(active);
            for q in 0..4usize {
                let live = (0..4).any(|l| active_bits[q * 4 + l] != 0);
                let want = match op {
                    VecUnOp::Sin => src.0[q].sin(),
                    VecUnOp::Cos => src.0[q].cos(),
                    VecUnOp::Exp => src.0[q].exp(),
                    _ => src.0[q].exp2(),
                }
                .to_f32s();
                for (l, &expected) in want.iter().enumerate() {
                    let lane = q * 4 + l;
                    if live {
                        let got_bits = got[lane].to_bits();
                        assert_eq!(got_bits, expected.to_bits(), "{op:?} lane {lane}");
                    } else {
                        assert_eq!(got[lane], -3.0, "{op:?} dead lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn loop_entry_and_end_match_lane_semantics() {
    // Two counters over `while (x < 8) { count += 1; x += 8; }`, one per loop entry form.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoopLt {
            a: 0,
            b: 1,
            exit: 5,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 3,
        },
        Op::MaskedAdd { dst: 0, a: 0, b: 2 },
        Op::LoopEnd { target: 1 },
        Op::StoreOutput { slot: 0, src: 10 },
        Op::LoadInput { dst: 4, slot: 0 },
        Op::Lt { dst: 5, a: 4, b: 1 },
        Op::LoopPush { cond: 5, exit: 12 },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 3,
        },
        Op::MaskedAdd { dst: 4, a: 4, b: 2 },
        Op::LoopEnd { target: 7 },
        Op::StoreOutput { slot: 1, src: 11 },
    ];
    let consts = vec![(1, 8.0), (2, 8.0), (3, 1.0)];
    let inputs = vec![lanes(|i| i as f32)];
    let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let fast_shader = shader(ops.clone(), 16, consts.clone());
    let mut vm = ShaderVm::new();
    vm.init_draw(&fast_shader, &[], &NullSampler);
    vm.exec_fragment(
        &fast_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut fast,
    );
    let slow_shader = shader(ops, 300, consts);
    let mut vm = ShaderVm::new();
    vm.init_draw(&slow_shader, &[], &NullSampler);
    vm.exec_fragment(
        &slow_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut slow,
    );
    for lane in 0..16usize {
        let expected = if lane < 8 { 1.0 } else { 0.0 };
        assert_eq!(fast[0][0].to_array()[lane], expected, "loopLt lane {lane}");
        assert_eq!(
            fast[0][1].to_array()[lane],
            expected,
            "loopPush lane {lane}"
        );
    }
    // The outlined helper takes a slice, so both register views must agree.
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(
                bits(fast[slot][lane]),
                bits(slow[slot][lane]),
                "slot {slot} lane {lane}"
            );
        }
    }
}

#[test]
fn mask_else_and_exit_if_match_lane_semantics() {
    // `if (x < 8) then += 1; else += 1;` then two early-exit blocks retire the taken lanes.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 8, a: 0, b: 1 },
        Op::MaskPush { cond: 8, skip: 6 },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 2,
        },
        Op::MaskElse { skip: 6 },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 2,
        },
        Op::MaskPop,
        Op::Eq { dst: 9, a: 0, b: 0 },
        Op::ExitIf {
            cond: 8,
            flag: 9,
            skip: 12,
        },
        Op::MaskedAdd {
            dst: 12,
            a: 12,
            b: 2,
        },
        Op::EndIfExit { flag: 9, skip: 12 },
        Op::MaskedAdd {
            dst: 13,
            a: 13,
            b: 2,
        },
        Op::MaskPop,
        Op::Eq {
            dst: 14,
            a: 0,
            b: 0,
        },
        Op::ExitIfCmp {
            op: CmpOp::Ge,
            a: 0,
            b: 1,
            flag: 14,
            skip: 18,
        },
        Op::MaskedAdd {
            dst: 15,
            a: 15,
            b: 2,
        },
        Op::EndIfExit { flag: 14, skip: 18 },
        Op::MaskedAdd {
            dst: 16,
            a: 16,
            b: 2,
        },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 1, src: 11 },
        Op::StoreOutput { slot: 2, src: 12 },
        Op::StoreOutput { slot: 3, src: 13 },
        Op::StoreOutput { slot: 4, src: 15 },
        Op::StoreOutput { slot: 5, src: 16 },
        Op::StoreOutput { slot: 6, src: 9 },
        Op::StoreOutput { slot: 7, src: 14 },
    ];
    let shader = shader(ops, 32, vec![(1, 8.0), (2, 1.0)]);
    let inputs = vec![lanes(|i| i as f32)];
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut outputs,
    );
    for lane in 0..16usize {
        let low = lane < 8;
        let got: Vec<f32> = (0..8)
            .map(|slot| out_slot(&outputs, slot).to_array()[lane])
            .collect();
        assert_eq!(got[0], if low { 1.0 } else { 0.0 }, "then lane {lane}");
        assert_eq!(got[1], if low { 0.0 } else { 1.0 }, "else lane {lane}");
        assert_eq!(
            got[2],
            if low { 0.0 } else { 1.0 },
            "exitIf body lane {lane}"
        );
        assert_eq!(got[3], 0.0, "exitIf tail lane {lane}");
        assert_eq!(
            got[4],
            if low { 1.0 } else { 0.0 },
            "exitIfCmp body lane {lane}"
        );
        assert_eq!(got[5], 0.0, "exitIfCmp tail lane {lane}");
        assert_eq!(got[6], 0.0, "exitIf flag lane {lane}");
        assert_eq!(got[7], 0.0, "exitIfCmp flag lane {lane}");
    }
}

#[test]
fn indexed_loads_match_across_fast_and_slow_paths() {
    // The `LoadUniformIndexed`/`LoadRegIndexed` fast tags must reproduce the wide
    // `exec_indexed` gather bit for bit for uniform, divergent, out-of-range, negative and
    // extreme raw i32 indices, at both a unit and a strided array stride.
    let uniforms: Vec<f32> = (0..48).map(|i| i as f32 * 0.25 - 3.0).collect();
    let mut ops = vec![Op::LoadInput { dst: 0, slot: 0 }];
    for k in 0..8u16 {
        ops.push(Op::LoadInput {
            dst: 10 + k,
            slot: 1 + k,
        });
    }
    ops.push(Op::LoadUniformIndexed {
        dst: 1,
        base: 0,
        idx: 0,
        stride: 1,
        len: 8,
    });
    ops.push(Op::LoadRegIndexed {
        dst: 2,
        base: 10,
        idx: 0,
        stride: 1,
        len: 8,
    });
    ops.push(Op::LoadUniformIndexed {
        dst: 3,
        base: 2,
        idx: 0,
        stride: 2,
        len: 4,
    });
    ops.push(Op::LoadRegIndexed {
        dst: 4,
        base: 10,
        idx: 0,
        stride: 2,
        len: 4,
    });
    for (slot, src) in (0u16..).zip([1u16, 2, 3, 4]) {
        ops.push(Op::StoreOutput { slot, src });
    }
    // Negative control: all four indexed ops must take the fast tags, not `Tag::Slow`.
    let mut compiled = Vec::new();
    assert!(fast_op::compile(&ops, &mut compiled));
    for (k, tag) in [
        (9usize, fast_op::Tag::LoadUniformIndexed),
        (10, fast_op::Tag::LoadRegIndexed),
        (11, fast_op::Tag::LoadUniformIndexed),
        (12, fast_op::Tag::LoadRegIndexed),
    ] {
        assert_eq!(compiled[k].tag(), tag, "op {k}");
    }
    let inputs: Vec<Lane16> = core::iter::once(lanes(|_| 0.0))
        .chain((0..8).map(|r: i32| lanes(move |i| (i as i32 + r * 5) as f32 * 0.5 - 2.0)))
        .collect();
    let patterns: [[i32; 16]; 8] = [
        [3; 16],
        core::array::from_fn(|i| (i % 5) as i32),
        [1000; 16],
        [-7; 16],
        [0; 16],
        [i32::MIN; 16],
        [i32::MAX; 16],
        core::array::from_fn(|i| [i32::MIN, -3, 0, 2, 6, 4, 1, -1, 3, 3, 3, 3, 3, 3, 3, 3][i]),
    ];
    let clamp = |idx: i32, len: u16| -> usize {
        if len == 0 || idx <= 0 {
            0
        } else {
            (idx as usize).min(usize::from(len - 1))
        }
    };
    for pattern in patterns {
        let mut case = inputs.clone();
        case[0] = Lane16::from_array(pattern.map(|n| f32::from_bits(n as u32)));
        let fast_shader = shader(ops.clone(), 32, Vec::new());
        let slow_shader = shader(ops.clone(), 300, Vec::new());
        let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&fast_shader, &uniforms, &NullSampler);
        vm.exec_fragment(
            &fast_shader,
            &uniforms,
            &NullSampler,
            &builtins(),
            &case,
            Lane16::all_ones(),
            &mut fast,
        );
        let mut vm = ShaderVm::new();
        vm.init_draw(&slow_shader, &uniforms, &NullSampler);
        vm.exec_fragment(
            &slow_shader,
            &uniforms,
            &NullSampler,
            &builtins(),
            &case,
            Lane16::all_ones(),
            &mut slow,
        );
        for (lane, &idx) in pattern.iter().enumerate() {
            let unit = clamp(idx, 8);
            let strided = clamp(idx, 4);
            let want = [
                uniforms[unit].to_bits(),
                inputs[1 + unit].to_array()[lane].to_bits(),
                uniforms[2 + strided * 2].to_bits(),
                inputs[1 + strided * 2].to_array()[lane].to_bits(),
            ];
            let got = [
                out_slot(&fast, 0).to_u32_array()[lane],
                out_slot(&fast, 1).to_u32_array()[lane],
                out_slot(&fast, 2).to_u32_array()[lane],
                out_slot(&fast, 3).to_u32_array()[lane],
            ];
            assert_eq!(got, want, "fast lane {lane} idx {idx}");
        }
        for slot in 0..4usize {
            assert_eq!(
                bits(out_slot(&fast, slot)),
                bits(out_slot(&slow, slot)),
                "slot {slot}"
            );
        }
    }
}

#[test]
fn store_reg_indexed_preserves_raw_bits_and_clamps_indices() {
    // Each source lane writes only its lane position at `base + clamp(idx) * stride`, so raw
    // words (NaN payloads, sign bits) round-trip and negative/huge indices clamp.
    let idx_bits: [i32; 16] = [0, 1, 2, 3, -1, 4, 7, 100, 0, 1, 2, 3, i32::MIN, 2, 1, 0];
    let src_bits: [u32; 16] = [
        0xDEAD_BEEF,
        0x7FC0_1234,
        0x8000_0000,
        0x3F80_0000,
        0x0000_0000,
        0xFFFF_FFFF,
        0x7F80_0000,
        0xFF80_0000,
        0x0000_0001,
        0x7FFF_FFFF,
        0x4000_0000,
        0xC000_0000,
        0x1234_5678,
        0x9ABC_DEF0,
        0xA5A5_5A5A,
        0x5A5A_A5A5,
    ];
    let initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
        if r == 0 {
            Lane16::from_array(idx_bits.map(|n| f32::from_bits(n as u32)))
        } else if r == 1 {
            Lane16::from_array(src_bits.map(f32::from_bits))
        } else if (10..15).contains(&r) {
            Lane16::splat_f32((r as f32) * 10.0)
        } else {
            Lane16::zero()
        }
    });
    let mask = lanes(|i| i as f32).lt(Lane16::splat_f32(10.0));
    for active in [Lane16::all_ones(), mask] {
        let op = Op::StoreRegIndexed {
            base: 10,
            idx: 0,
            stride: 1,
            len: 4,
            src: 1,
        };
        let (fast, slow) = run_both(op, &initial, active);
        let active_bits = bits(active);
        let mut want = initial;
        for (lane, &idx) in idx_bits.iter().enumerate() {
            if active_bits[lane] == 0 {
                continue;
            }
            let k = if idx <= 0 { 0 } else { (idx as usize).min(3) };
            let off = 10 + k;
            let (q, l) = (lane / 4, lane % 4);
            let mut words = want[off].0[q].to_bits();
            words[l] = src_bits[lane];
            want[off].0[q] = Lane4::from_bits(words);
        }
        for r in 0..FAST_REG_CAP {
            assert_eq!(bits(fast[r]), bits(slow[r]), "{op:?} reg {r}");
            assert_eq!(bits(fast[r]), bits(want[r]), "{op:?} reg {r}");
        }
    }
}

#[test]
fn fast_sample2d_matches_exec_sample_for_overlap_and_dead_quads() {
    // The direct-into-registers `Tag::Sample2D` path must match `exec_sample` for a live
    // batch, a partially active batch whose dead quads keep their old values, and a `u`
    // that overlaps the output window.
    let cases = [
        Op::Sample2D {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
        },
        Op::Sample2D {
            dst: 10,
            sampler: 0,
            u: 10,
            v: 11,
        },
        Op::Sample2D {
            dst: 0,
            sampler: 0,
            u: 11,
            v: 10,
        },
    ];
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
    let initial: [Lane16; FAST_REG_CAP] =
        core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
    let sampler = NullSampler;
    let ctx = Ctx {
        uniforms: &[],
        samplers: &sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    for op in cases {
        for active in [Lane16::all_ones(), partial] {
            let mut expected = initial;
            exec_sample(&mut expected, &ctx, &active, op);
            let mut actual = initial;
            let mut compiled = Vec::new();
            assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
            assert_eq!(compiled[0].tag(), fast_op::Tag::Sample2D, "{op:?}");
            let mut vert = [Lane16::zero(); 4];
            let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs = Outs {
                vert: Some(&mut vert),
                frag: Some(&mut frag),
            };
            fast_op::run(
                &compiled,
                &[op],
                FastRegs(&mut actual),
                &mut LaneMasks::new(),
                &ctx,
                &mut outs,
                active,
            );
            for (a, e) in actual.into_iter().zip(expected) {
                assert_eq!(bits(a), bits(e), "{op:?}");
            }
        }
    }
}

/// One control-flow program: its ops, constant table and register count.
type ControlFlowProgram = (Vec<Op>, Vec<(u16, f32)>, usize);

/// The loop and early-exit programs the control-flow tests share.
fn control_flow_programs() -> [ControlFlowProgram; 2] {
    let loop_ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoopLt {
            a: 0,
            b: 1,
            exit: 5,
        },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 3,
        },
        Op::MaskedAdd { dst: 0, a: 0, b: 2 },
        Op::LoopEnd { target: 1 },
        Op::StoreOutput { slot: 0, src: 10 },
        Op::LoadInput { dst: 4, slot: 0 },
        Op::Lt { dst: 5, a: 4, b: 1 },
        Op::LoopPush { cond: 5, exit: 12 },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 3,
        },
        Op::MaskedAdd { dst: 4, a: 4, b: 2 },
        Op::LoopEnd { target: 7 },
        Op::StoreOutput { slot: 1, src: 11 },
    ];
    let exit_ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 8, a: 0, b: 1 },
        Op::MaskPush { cond: 8, skip: 6 },
        Op::MaskedAdd {
            dst: 10,
            a: 10,
            b: 2,
        },
        Op::MaskElse { skip: 6 },
        Op::MaskedAdd {
            dst: 11,
            a: 11,
            b: 2,
        },
        Op::MaskPop,
        Op::Eq { dst: 9, a: 0, b: 0 },
        Op::ExitIf {
            cond: 8,
            flag: 9,
            skip: 12,
        },
        Op::MaskedAdd {
            dst: 12,
            a: 12,
            b: 2,
        },
        Op::EndIfExit { flag: 9, skip: 12 },
        Op::MaskedAdd {
            dst: 13,
            a: 13,
            b: 2,
        },
        Op::MaskPop,
        Op::Eq {
            dst: 14,
            a: 0,
            b: 0,
        },
        Op::ExitIfCmp {
            op: CmpOp::Ge,
            a: 0,
            b: 1,
            flag: 14,
            skip: 18,
        },
        Op::MaskedAdd {
            dst: 15,
            a: 15,
            b: 2,
        },
        Op::EndIfExit { flag: 14, skip: 18 },
        Op::MaskedAdd {
            dst: 16,
            a: 16,
            b: 2,
        },
        Op::MaskPop,
        Op::StoreOutput { slot: 0, src: 10 },
        Op::StoreOutput { slot: 1, src: 11 },
        Op::StoreOutput { slot: 2, src: 12 },
        Op::StoreOutput { slot: 3, src: 13 },
        Op::StoreOutput { slot: 4, src: 15 },
        Op::StoreOutput { slot: 5, src: 16 },
        Op::StoreOutput { slot: 6, src: 9 },
        Op::StoreOutput { slot: 7, src: 14 },
    ];
    [
        (loop_ops, vec![(1, 8.0), (2, 8.0), (3, 1.0)], 16),
        (exit_ops, vec![(1, 8.0), (2, 1.0)], 32),
    ]
}

#[test]
fn lowered_control_flow_runs_without_the_wide_stream() {
    // `LoopLt`/`ExitIfCmp` and the rest of the control set have inline bodies, so a lowered
    // stream must reproduce the wide interpreter with an empty `slow_ops` slice.
    for (ops, consts, _) in control_flow_programs() {
        let lowered = fast_op::try_lower(&ops).expect("control flow lowers");
        assert_eq!(lowered.len(), ops.len());
        let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
        let mut slow_regs = fast_regs;
        for &(reg, value) in &consts {
            fast_regs[usize::from(reg)] = Lane16::splat_f32(value);
            slow_regs[usize::from(reg)] = Lane16::splat_f32(value);
        }
        let inputs = vec![lanes(|i| i as f32)];
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &inputs,
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let active = Lane16::all_ones();
        let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow_frag = fast_frag;
        let mut fast_out = Outs {
            vert: None,
            frag: Some(&mut fast_frag),
        };
        let mut slow_out = Outs {
            vert: None,
            frag: Some(&mut slow_frag),
        };
        let fast_mask = fast_op::run(
            &lowered,
            &[],
            FastRegs(&mut fast_regs),
            &mut LaneMasks::new(),
            &ctx,
            &mut fast_out,
            active,
        );
        let slow_mask = run_slow(
            SliceRegs(&mut slow_regs),
            &mut LaneMasks::new(),
            &ctx,
            &mut slow_out,
            &ops,
            active,
        );
        for (fast, slow) in fast_regs.into_iter().zip(slow_regs) {
            assert_eq!(bits(fast), bits(slow));
        }
        assert_eq!(bits(fast_mask), bits(slow_mask));
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(bits(fast_frag[slot][lane]), bits(slow_frag[slot][lane]));
            }
        }
    }
}

#[test]
fn compact_for_program_keeps_fragment_results_bit_identical() {
    let inputs = vec![lanes(|i| i as f32)];
    let masked_ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip: 8 },
        Op::MaskedSub { dst: 4, a: 0, b: 2 },
        Op::MaskedMul { dst: 5, a: 0, b: 3 },
        Op::MaskedMulAdd {
            dst: 6,
            a: 0,
            b: 3,
            c: 2,
        },
        Op::VecMaskedFmaddS {
            count: 2,
            dst: 4,
            a: 4,
            s: 3,
            c: 2,
        },
        Op::MaskPop,
        Op::ReturnVec4 { src: 4 },
    ];
    let mut programs = control_flow_programs().to_vec();
    programs.push((masked_ops, vec![(2, 3.0), (3, 0.5)], 16));
    for (ops, consts, num_regs) in programs {
        let len = ops.len();
        let mut raw = shader(ops, num_regs, consts);
        raw.reflection
            .attributes
            .push(crate::shader::ir::AttribDesc {
                name: "a_pos".into(),
                location: Some(0),
                ty: crate::shader::ir::GlType::Vec4,
                slot_start: 0,
                active: true,
            });
        assert!(raw.fast_ops.is_none(), "a hand-built shader starts wide");
        assert_eq!(raw.op_count(), len);
        let before = run_fragment(&raw, &inputs, Lane16::all_ones());
        let wide_bytes = raw.compiled_op_bytes();
        let mut compacted = raw.clone();
        compacted.compact_for_program();
        assert!(compacted.fast_ops.is_some(), "every op here packs");
        assert!(compacted.ops.is_empty(), "the wide stream is dropped");
        assert_eq!(
            compacted.op_count(),
            len,
            "the op count survives compaction"
        );
        assert!(
            compacted.compiled_op_bytes() < wide_bytes,
            "8 B/op beats 12 B/op"
        );
        assert!(
            compacted.reflection.attributes.is_empty(),
            "link-only tables go"
        );
        let after = run_fragment(&compacted, &inputs, Lane16::all_ones());
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(
                    bits(before.0[slot][lane]),
                    bits(after.0[slot][lane]),
                    "{slot}"
                );
            }
        }
        assert_eq!(
            bits(before.1),
            bits(after.1),
            "the surviving mask must match"
        );
    }
}

#[test]
fn compact_for_program_keeps_the_wide_stream_for_cold_ops() {
    // Negative control: `Sign` reaches `Tag::RareMath`, which re-reads the original op, and a
    // register file past `FAST_REG_CAP` cannot use the fixed path either.
    let inputs = vec![lanes(|i| i as f32)];
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Sign { dst: 4, src: 0 },
        Op::ReturnVec4 { src: 4 },
    ];
    let mut cold = shader(ops, 8, Vec::new());
    let before = run_fragment(&cold, &inputs, Lane16::all_ones());
    cold.compact_for_program();
    assert!(cold.fast_ops.is_none(), "a cold op keeps the wide stream");
    assert_eq!(cold.op_count(), 3);
    let after = run_fragment(&cold, &inputs, Lane16::all_ones());
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(bits(before.0[slot][lane]), bits(after.0[slot][lane]));
        }
    }
    assert_eq!(bits(before.1), bits(after.1));

    let mut wide = shader(vec![Op::Mov { dst: 1, src: 0 }], 300, Vec::new());
    wide.compact_for_program();
    assert!(
        wide.fast_ops.is_none(),
        "past the register cap the stream stays wide"
    );
    assert_eq!(wide.op_count(), 1);
}

#[test]
fn compact_for_program_compacts_mod() {
    // `Mod` has a direct four-quad body in the packed interpreter, so it must lower like
    // `FloorMod` and keep the bit-exact result.
    let inputs = vec![lanes(|i| (i as f32) * 0.75 - 3.0)];
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Mod { dst: 4, a: 0, b: 2 },
        Op::ReturnVec4 { src: 4 },
    ];
    let mut compacted = shader(ops, 8, vec![(2, 3.0)]);
    let before = run_fragment(&compacted, &inputs, Lane16::all_ones());
    compacted.compact_for_program();
    let fast = compacted.fast_ops.as_deref().expect("Mod compacts");
    assert!(
        fast.iter().any(|op| op.tag() == fast_op::Tag::Mod),
        "{fast:?}"
    );
    assert!(compacted.ops.is_empty(), "the wide stream is dropped");
    assert_eq!(compacted.op_count(), 3);
    let after = run_fragment(&compacted, &inputs, Lane16::all_ones());
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(bits(before.0[slot][lane]), bits(after.0[slot][lane]));
        }
    }
    assert_eq!(bits(before.1), bits(after.1));
}
