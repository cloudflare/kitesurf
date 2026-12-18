// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{
    exec_sample, fast_op, run_slow, Ctx, FastRegs, FragmentBuiltins, LaneMasks, Outs, ShaderVm,
    SliceRegs, VertexBuiltins, FAST_REG_CAP,
};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{
    builtin_id, BitCast, BitOp, BitUnOp, CmpOp, CompiledShader, IntBinOp, IntUnOp, NullSampler, Op,
    RawShader, ShaderReflection, ShaderStage, TextureSampler, VecBinOp, VecUnOp, MAX_MRT_OUTPUTS,
};

mod sample;
mod vec;

pub(super) fn shader(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> CompiledShader {
    // The VM trusts `builtin_mask`, so a hand-built shader must report its own loads.
    let mut reflection = ShaderReflection::default();
    for op in &ops {
        if let Op::LoadBuiltin { id, .. } = *op {
            reflection.builtin_mask |= 1u16 << id;
        }
    }
    CompiledShader {
        stage: ShaderStage::Fragment,
        setup_ops: Vec::new(),
        ops,
        num_regs,
        const_inits: consts,
        uniform_inits: Vec::new(),
        const_pool: Vec::new(),
        fast_ops: None,
        reflection,
        id: 0,
    }
}

pub(super) fn lanes(f: impl Fn(usize) -> f32) -> Lane16 {
    Lane16::from_array(core::array::from_fn(f))
}

pub(super) fn bits(lane: Lane16) -> [u32; 16] {
    let mut out = [0u32; 16];
    for q in 0..4usize {
        out[q * 4..q * 4 + 4].copy_from_slice(&lane.0[q].to_bits());
    }
    out
}

/// Runs one op through the fast and slow interpreters and returns both register files.
pub(super) fn run_both(
    op: Op,
    initial: &[Lane16; FAST_REG_CAP],
    active: Lane16,
) -> ([Lane16; FAST_REG_CAP], [Lane16; FAST_REG_CAP]) {
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut compiled = Vec::new();
    assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
    let mut fast_regs = *initial;
    let mut slow_regs = *initial;
    let mut fast_masks = LaneMasks::new();
    let mut slow_masks = LaneMasks::new();
    let mut fast_outs = Outs {
        vert: None,
        frag: None,
    };
    let mut slow_outs = Outs {
        vert: None,
        frag: None,
    };
    let _ = fast_op::run(
        &compiled,
        &[op],
        FastRegs(&mut fast_regs),
        &mut fast_masks,
        &ctx,
        &mut fast_outs,
        active,
    );
    let _ = run_slow(
        SliceRegs(&mut slow_regs),
        &mut slow_masks,
        &ctx,
        &mut slow_outs,
        &[op],
        active,
    );
    (fast_regs, slow_regs)
}

pub(super) fn builtins() -> FragmentBuiltins {
    FragmentBuiltins {
        frag_coord_x: lanes(|i| i as f32 + 0.5),
        frag_coord_y: lanes(|i| (i as f32) * 2.0),
        frag_coord_z: lanes(|_| 0.25),
        frag_coord_w: lanes(|_| 1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    }
}

/// Sampler that echoes its inputs, so a test can see exactly which texels the VM fetched.
pub(super) struct EchoSampler;

impl TextureSampler for EchoSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        [u, v, u, v]
    }

    fn sample_2d_lod(&self, _sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        [u, v, lod, u.add(v).add(lod)]
    }

    fn sample_cube(&self, _sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        [x, y, z, x]
    }

    fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        [x, y, lod, x.mul(y).add(lod)]
    }

    fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
        (8.0, 8.0)
    }
}

/// Runs one fragment shader and returns its outputs plus the lanes that survived.
pub(super) fn run_fragment(
    shader: &CompiledShader,
    inputs: &[Lane16],
    active: Lane16,
) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
    let mut out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(shader, &[], &NullSampler);
    let mask = vm.exec_fragment(
        shader,
        &[],
        &NullSampler,
        &builtins(),
        inputs,
        active,
        &mut out,
    );
    (out, mask)
}

#[test]
fn batch_sample_preserves_inactive_lanes() {
    let active = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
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
    for op in [
        Op::Sample2D {
            dst: 1,
            sampler: 0,
            u: 1,
            v: 2,
        },
        Op::Sample2DLod {
            dst: 1,
            sampler: 0,
            u: 1,
            v: 2,
            lod: 3,
        },
        Op::SampleCube {
            dst: 1,
            sampler: 0,
            x: 1,
            y: 2,
            z: 3,
        },
    ] {
        let initial: [Lane16; 8] = core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
        let mut expected = initial;
        for q in 0..4 {
            if !active.0[q].mask_any() {
                continue;
            }
            let out = match op {
                Op::Sample2D { .. } => sampler.sample_2d(0, initial[1].0[q], initial[2].0[q]),
                Op::Sample2DLod { .. } => {
                    sampler.sample_2d_lod(0, initial[1].0[q], initial[2].0[q], initial[3].0[q])
                }
                Op::SampleCube { .. } => {
                    sampler.sample_cube(0, initial[1].0[q], initial[2].0[q], initial[3].0[q])
                }
                _ => unreachable!(),
            };
            for c in 0..4 {
                expected[1 + c].0[q] = Lane4::select(active.0[q], out[c], expected[1 + c].0[q]);
            }
        }
        let mut actual = initial;
        exec_sample(&mut actual, &ctx, &active, op);
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert_eq!(bits(actual), bits(expected), "{op:?}");
        }
    }
}

#[test]
fn fast_slow_parity() {
    let mut ops = vec![
        Op::VecMov {
            count: 3,
            dst: 1,
            src: 0,
        },
        Op::VecMaskedMov {
            count: 3,
            dst: 1,
            src: 0,
        },
        Op::VecFmaddS {
            count: 3,
            dst: 1,
            a: 0,
            s: 1,
            c: 4,
        },
        Op::VecFmsubS {
            count: 3,
            dst: 1,
            a: 0,
            s: 1,
            c: 4,
        },
        Op::VecFmadd {
            count: 3,
            dst: 1,
            a: 0,
            b: 4,
            c: 8,
        },
        Op::VecSelect {
            count: 3,
            dst: 1,
            cond: 1,
            t: 0,
            f: 4,
        },
        Op::VecUn {
            op: VecUnOp::Neg,
            count: 3,
            dst: 1,
            src: 0,
        },
        Op::VecMaskedFmaddS {
            count: 3,
            dst: 1,
            a: 0,
            s: 1,
            c: 4,
        },
        Op::LoadInput { dst: 1, slot: 0 },
        Op::LoadInput { dst: 1, slot: 99 },
        Op::VecLoadInput {
            dst: 1,
            slot: 0,
            count: 3,
        },
        // A slot past one byte and a range past the fast file fall back to `Tag::Slow`.
        Op::VecLoadInput {
            dst: 1,
            slot: 300,
            count: 3,
        },
        Op::StoreOutput { src: 1, slot: 3 },
        Op::StoreOutput { src: 1, slot: 999 },
        Op::VecStoreOutput {
            src: 1,
            slot: 0,
            count: 3,
        },
        Op::VecStoreOutput {
            src: 1,
            slot: 300,
            count: 3,
        },
        Op::LoadBuiltin { dst: 1, id: 0 },
        Op::LoadBuiltin { dst: 1, id: 99 },
        Op::Sample2D {
            dst: 1,
            sampler: 0,
            u: 0,
            v: 4,
        },
        Op::Sample2DLod {
            dst: 1,
            sampler: 0,
            u: 0,
            v: 4,
            lod: 8,
        },
        Op::SampleCube {
            dst: 1,
            sampler: 0,
            x: 0,
            y: 4,
            z: 8,
        },
        Op::TexelFetch2D {
            dst: 1,
            sampler: 0,
            x: 0,
            y: 4,
            lod: 8,
        },
        Op::TextureSize2D {
            dst: 1,
            sampler: 0,
            lod: 8,
        },
        Op::DfDx { dst: 1, src: 0 },
        Op::DfDy { dst: 1, src: 0 },
        Op::Fwidth { dst: 1, src: 0 },
        Op::Sin { dst: 1, src: 0 },
        Op::Cos { dst: 1, src: 0 },
        Op::SinCos {
            dst_sin: 1,
            dst_cos: 2,
            src: 0,
        },
        Op::Exp2 { dst: 1, src: 0 },
        Op::Log2 { dst: 1, src: 0 },
        Op::Asin { dst: 1, src: 0 },
        Op::Acos { dst: 1, src: 0 },
        Op::Tanh { dst: 1, src: 0 },
        Op::Tan { dst: 1, src: 0 },
        Op::Atan { dst: 1, src: 0 },
        Op::Sinh { dst: 1, src: 0 },
        Op::Cosh { dst: 1, src: 0 },
        Op::Exp { dst: 1, src: 0 },
        Op::Log { dst: 1, src: 0 },
        Op::Mod { dst: 1, a: 0, b: 4 },
        Op::FloorMod { dst: 1, a: 0, b: 4 },
        Op::Cross3 { dst: 1, a: 0, b: 4 },
        Op::Sign { dst: 1, src: 0 },
        Op::Trunc { dst: 1, src: 0 },
        Op::Ceil { dst: 1, src: 0 },
        Op::Round { dst: 1, src: 0 },
        Op::BitBin {
            op: BitOp::And,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::BitBin {
            op: BitOp::Or,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::BitBin {
            op: BitOp::Xor,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::BitBin {
            op: BitOp::Shl,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::BitBin {
            op: BitOp::Shr,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::Pow { dst: 1, a: 0, b: 4 },
        Op::Atan2 { dst: 1, y: 0, x: 4 },
        Op::Step {
            dst: 1,
            edge: 4,
            x: 0,
        },
        Op::LoadConst { dst: 1, idx: 0 },
    ];
    for op in [
        VecUnOp::Floor,
        VecUnOp::Fract,
        VecUnOp::Abs,
        VecUnOp::Sqrt,
        VecUnOp::Exp,
        VecUnOp::Exp2,
        VecUnOp::Sin,
        VecUnOp::Cos,
    ] {
        ops.push(Op::VecUn {
            op,
            count: 3,
            dst: 1,
            src: 0,
        });
    }
    for op in [
        VecBinOp::Add,
        VecBinOp::Sub,
        VecBinOp::Mul,
        VecBinOp::Div,
        VecBinOp::Min,
        VecBinOp::Max,
        VecBinOp::Step,
        VecBinOp::StepR,
        VecBinOp::SubR,
        VecBinOp::DivR,
    ] {
        ops.push(Op::VecBin {
            op,
            count: 3,
            dst: 1,
            a: 0,
            b: 4,
        });
        ops.push(Op::VecBinS {
            op,
            count: 3,
            dst: 1,
            a: 0,
            s: 1,
        });
    }
    let inputs = [lanes(|i| i as f32 - 3.0)];
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
    for fragment in [false, true] {
        for active in [Lane16::all_ones(), partial, Lane16::zero()] {
            for &op in &ops {
                let original = core::array::from_fn::<_, FAST_REG_CAP, _>(|r| {
                    lanes(|i| (r as f32 + 1.0) * (i as f32 - 4.0))
                });
                let mut fast_regs = original;
                let mut slow_regs = original;
                let mut fast_vert = [Lane16::splat_f32(17.0); 4];
                let mut slow_vert = fast_vert;
                let mut fast_frag = [[Lane16::splat_f32(17.0); 4]; MAX_MRT_OUTPUTS];
                let mut slow_frag = fast_frag;
                let mut fast_out = Outs {
                    vert: Some(&mut fast_vert),
                    frag: Some(&mut fast_frag),
                };
                let mut slow_out = Outs {
                    vert: Some(&mut slow_vert),
                    frag: Some(&mut slow_frag),
                };
                let ctx = Ctx {
                    uniforms: &[],
                    samplers: &NullSampler,
                    builtins: &[Lane16::splat_f32(3.5), Lane16::splat_f32(-2.0)],
                    inputs: &inputs,
                    const_pool: &[],
                    fragment,
                    deriv_scale: 1.0,
                };
                let mut fast_masks = LaneMasks::new();
                let mut slow_masks = LaneMasks::new();
                let mut compiled = Vec::new();
                assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
                let fast_mask = fast_op::run(
                    &compiled,
                    &[op],
                    FastRegs(&mut fast_regs),
                    &mut fast_masks,
                    &ctx,
                    &mut fast_out,
                    active,
                );
                let slow_mask = run_slow(
                    SliceRegs(&mut slow_regs),
                    &mut slow_masks,
                    &ctx,
                    &mut slow_out,
                    &[op],
                    active,
                );
                assert_eq!(bits(fast_mask), bits(slow_mask), "{op:?}");
                for (fast, slow) in fast_regs.into_iter().zip(slow_regs) {
                    assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                }
                for (fast, slow) in fast_vert.into_iter().zip(slow_vert) {
                    assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                }
                for (fast, slow) in fast_frag
                    .into_iter()
                    .flatten()
                    .zip(slow_frag.into_iter().flatten())
                {
                    assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                }
            }
        }
    }
}

/// Runs one binary op on r0/r4 through the packed and wide interpreters, returning r1.
pub(super) fn bit_op_both(op: Op, a: f32, b: f32) -> (Lane16, Lane16) {
    bit_op_lanes_both(op, [a; 16], [b; 16])
}

/// Runs one binary op with per-lane operands through both interpreters, returning r1.
pub(super) fn bit_op_lanes_both(op: Op, a: [f32; 16], b: [f32; 16]) -> (Lane16, Lane16) {
    let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
    fast_regs[0] = Lane16::from_array(a);
    fast_regs[4] = Lane16::from_array(b);
    let mut slow_regs = fast_regs;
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
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut fast_masks = LaneMasks::new();
    let mut slow_masks = LaneMasks::new();
    let active = Lane16::all_ones();
    let mut compiled = Vec::new();
    assert!(fast_op::compile(&[op], &mut compiled), "{op:?} encodes");
    fast_op::run(
        &compiled,
        &[op],
        FastRegs(&mut fast_regs),
        &mut fast_masks,
        &ctx,
        &mut fast_out,
        active,
    );
    run_slow(
        SliceRegs(&mut slow_regs),
        &mut slow_masks,
        &ctx,
        &mut slow_out,
        &[op],
        active,
    );
    (fast_regs[1], slow_regs[1])
}

/// Runs `ops` through the packed and wide interpreters, returning both register files.
pub(super) fn run_ops_both(
    ops: &[Op],
    inputs: &[Lane16],
    active: Lane16,
) -> ([Lane16; FAST_REG_CAP], [Lane16; FAST_REG_CAP]) {
    let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
    let mut slow_regs = fast_regs;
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
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs,
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut fast_masks = LaneMasks::new();
    let mut slow_masks = LaneMasks::new();
    let mut compiled = Vec::new();
    assert!(fast_op::compile(ops, &mut compiled), "{ops:?} encodes");
    fast_op::run(
        &compiled,
        ops,
        FastRegs(&mut fast_regs),
        &mut fast_masks,
        &ctx,
        &mut fast_out,
        active,
    );
    run_slow(
        SliceRegs(&mut slow_regs),
        &mut slow_masks,
        &ctx,
        &mut slow_out,
        ops,
        active,
    );
    (fast_regs, slow_regs)
}

/// True when the quad holding `lane` is live; the dot3 ops are quad-granular.
pub(super) fn quad_live(active: Lane16, lane: usize) -> bool {
    active.0[lane / 4].mask_any()
}

/// Scalar `ReduceDot3`: min/max of `count` dot products with the VM's `a < b` tie rule.
pub(super) fn reduce_reference(
    inputs: &[Lane16],
    base: usize,
    count: u8,
    is_min: bool,
    active: Lane16,
) -> Lane16 {
    let mut out = [0.0f32; 16];
    for (lane, slot) in out.iter_mut().enumerate() {
        if !quad_live(active, lane) {
            continue;
        }
        let x = inputs[0].to_array()[lane];
        let y = inputs[1].to_array()[lane];
        let z = inputs[2].to_array()[lane];
        let at = |k: usize| {
            (
                inputs[base + 3 * k].to_array()[lane],
                inputs[base + 3 * k + 1].to_array()[lane],
                inputs[base + 3 * k + 2].to_array()[lane],
            )
        };
        let (cx, cy, cz) = at(0);
        let mut acc = (x * cx + y * cy) + z * cz;
        for k in 1..usize::from(count) {
            let (cx, cy, cz) = at(k);
            let dot = (x * cx + y * cy) + z * cz;
            acc = if is_min {
                if dot < acc {
                    dot
                } else {
                    acc
                }
            } else if acc < dot {
                dot
            } else {
                acc
            };
        }
        *slot = acc;
    }
    Lane16::from_array(out)
}

/// Scalar self-seeded `ArgDot3` (`cmp == Gt`) for one destination channel.
pub(super) fn arg_reference(
    inputs: &[Lane16],
    base: usize,
    count: u8,
    active: Lane16,
    channel: usize,
) -> Lane16 {
    let mut out = [0.0f32; 16];
    for (lane, slot) in out.iter_mut().enumerate() {
        if !quad_live(active, lane) {
            continue;
        }
        let d = [
            inputs[0].to_array()[lane],
            inputs[1].to_array()[lane],
            inputs[2].to_array()[lane],
        ];
        let at = |k: usize| {
            [
                inputs[base + 3 * k].to_array()[lane],
                inputs[base + 3 * k + 1].to_array()[lane],
                inputs[base + 3 * k + 2].to_array()[lane],
            ]
        };
        let mut acc = at(0);
        let mut best = (d[0] * acc[0] + d[1] * acc[1]) + d[2] * acc[2];
        for k in 1..usize::from(count) {
            let c = at(k);
            let dot = (d[0] * c[0] + d[1] * c[1]) + d[2] * c[2];
            if dot > best {
                best = dot;
                acc = c;
            }
        }
        *slot = acc[channel];
    }
    Lane16::from_array(out)
}

#[test]
fn integer_bitwise_ops_use_raw_i32_words() {
    // 6 & 3 = 2, 6 | 3 = 7, 6 ^ 3 = 5, and `~5` (5 ^ -1) = -6 over raw two's-complement
    // words; the inputs and results are lane bit patterns, not numeric f32 values.
    let cases = [
        (BitOp::And, 6i32, 3i32, 2i32),
        (BitOp::Or, 6, 3, 7),
        (BitOp::Xor, 6, 3, 5),
        (BitOp::Xor, 5, -1, -6),
        (BitOp::Shl, 1, 4, 16),
        (BitOp::Shr, 32, 2, 8),
        (BitOp::Shr, -16, 2, -4),
    ];
    for (bit, a, b, want) in cases {
        let op = Op::BitBin {
            op: bit,
            dst: 1,
            a: 0,
            b: 4,
        };
        let (fast, slow) = bit_op_both(op, f32::from_bits(a as u32), f32::from_bits(b as u32));
        assert_eq!(fast.to_i32_array(), [want; 16], "{op:?} on FastRegs");
        assert_eq!(slow.to_i32_array(), [want; 16], "{op:?} on SliceRegs");
    }
    // Negative control: float bit patterns are words, so 6.0 & 3.0 keeps 0x4040_0000.
    let op = Op::BitBin {
        op: BitOp::And,
        dst: 1,
        a: 0,
        b: 4,
    };
    let (fast, slow) = bit_op_both(op, 6.0, 3.0);
    assert_eq!(fast.to_u32_array(), [0x4040_0000; 16], "{op:?} on FastRegs");
    assert_eq!(
        slow.to_u32_array(),
        [0x4040_0000; 16],
        "{op:?} on SliceRegs"
    );
}

#[test]
fn unsigned_right_shift_is_logical() {
    // 0xBC00_0000u >> 24u is 0x00BC, not the 0xFFFF_FFBC an arithmetic shift produces.
    let cases = [
        (
            BitOp::UShr,
            f32::from_bits(0xBC00_0000),
            f32::from_bits(24),
            0xBC,
        ),
        (
            BitOp::UShr,
            f32::from_bits(0xBC00_0000),
            f32::from_bits(16),
            0xBC00,
        ),
        // The count masks to five bits: `33 & 31` shifts by one.
        (BitOp::UShr, f32::from_bits(256), f32::from_bits(33), 128),
        (
            BitOp::UShr,
            f32::from_bits((-16i32) as u32),
            f32::from_bits(2),
            0x3FFF_FFFC,
        ),
        // Negative controls: `Shr` stays arithmetic and sign-extends.
        (
            BitOp::Shr,
            f32::from_bits(0xBC00_0000),
            f32::from_bits(24),
            (-68i32) as u32,
        ),
        (
            BitOp::Shr,
            f32::from_bits((-16i32) as u32),
            f32::from_bits(2),
            (-4i32) as u32,
        ),
    ];
    for (bit, a, b, want) in cases {
        let op = Op::BitBin {
            op: bit,
            dst: 1,
            a: 0,
            b: 4,
        };
        let (fast, slow) = bit_op_both(op, a, b);
        assert_eq!(fast.to_u32_array(), [want; 16], "{op:?} on FastRegs");
        assert_eq!(slow.to_u32_array(), [want; 16], "{op:?} on SliceRegs");
    }
}

#[test]
fn integer_bitwise_ops_keep_raw_high_bits() {
    // High-bit words stay intact: `packHalf2x16(vec2(0.0, -1.0))` is the raw word 0xBC00_0000.
    let packed = 0xBC00_0000u32;
    let hi = 0x8000_0000u32;
    let cases = [
        (BitOp::And, f32::from_bits(packed), f32::from_bits(65535), 0),
        (BitOp::And, f32::from_bits(hi), f32::from_bits(65535), 0),
        (BitOp::And, f32::from_bits(hi), f32::from_bits(hi), hi),
        (
            BitOp::Xor,
            f32::from_bits(packed),
            f32::from_bits(packed),
            0,
        ),
        (
            BitOp::Xor,
            f32::from_bits(hi),
            f32::from_bits(u32::MAX),
            0x7FFF_FFFF,
        ),
        (
            BitOp::Shr,
            f32::from_bits(packed),
            f32::from_bits(16),
            (-17408i32) as u32,
        ),
        // Non-finite float patterns are raw words too, not converted to zero.
        (
            BitOp::And,
            f32::NAN,
            f32::from_bits(0x7FFF_FFFF),
            0x7FC0_0000,
        ),
        (
            BitOp::And,
            f32::INFINITY,
            f32::from_bits(0x7FFF_FFFF),
            0x7F80_0000,
        ),
    ];
    for (bit, a, b, want) in cases {
        let op = Op::BitBin {
            op: bit,
            dst: 1,
            a: 0,
            b: 4,
        };
        let (fast, slow) = bit_op_both(op, a, b);
        assert_eq!(fast.to_u32_array(), [want; 16], "{op:?} on FastRegs");
        assert_eq!(slow.to_u32_array(), [want; 16], "{op:?} on SliceRegs");
    }
}

/// Scalar raw-word model for the `BitOp` lanes.
fn bit_ref(op: BitOp, a: u32, b: u32) -> u32 {
    match op {
        BitOp::And => a & b,
        BitOp::Or => a | b,
        BitOp::Xor => a ^ b,
        BitOp::Shl => (a as i32).wrapping_shl(b) as u32,
        BitOp::Shr => (a as i32).wrapping_shr(b) as u32,
        BitOp::UShr => a.wrapping_shr(b),
    }
}

fn check_bit_lanes(bit: BitOp, a: [u32; 16], b: [u32; 16]) {
    let op = Op::BitBin {
        op: bit,
        dst: 1,
        a: 0,
        b: 4,
    };
    let (fast, slow) = bit_op_lanes_both(op, a.map(f32::from_bits), b.map(f32::from_bits));
    let want: [u32; 16] = core::array::from_fn(|i| bit_ref(bit, a[i], b[i]));
    assert_eq!(fast.to_u32_array(), want, "{bit:?} on FastRegs");
    assert_eq!(slow.to_u32_array(), want, "{bit:?} on SliceRegs");
}

#[test]
fn bitwise_simd_matches_scalar_across_lanes_and_shifts() {
    let a: [u32; 16] = [
        6,
        u32::MAX,
        0,
        (-16i32) as u32,
        0xBC00_0000,
        0x8000_0000,
        0x7FFF_FFFF,
        0xDEAD_BEEF,
        0xBF00_0000,
        0x3F00_0000,
        0x3B9A_CA00,
        0xC465_3600,
        0x7FC0_0000,
        0x7F80_0000,
        0xFF80_0000,
        0x0000_0001,
    ];
    let b_mixed: [u32; 16] = [3, 2, 1, 2, 24, 16, 0, 24, 1, 3, 7, 11, 1, 1, 1, 1];
    for bit in [BitOp::And, BitOp::Or, BitOp::Xor] {
        check_bit_lanes(bit, a, b_mixed);
    }
    // BitNot lowers to `x ^ -1`; check it against the same raw-word model.
    check_bit_lanes(BitOp::Xor, a, [u32::MAX; 16]);
    // Uniform shifts cover 0/1/31/32, and `per_quad` gives each quad one uniform count.
    for bit in [BitOp::Shl, BitOp::Shr, BitOp::UShr] {
        for amount in [0, 1, 31, 32, (-1i32) as u32, 33] {
            check_bit_lanes(bit, a, [amount; 16]);
        }
        check_bit_lanes(bit, a, b_mixed);
        let per_quad = [0, 0, 0, 0, 1, 1, 1, 1, 31, 31, 31, 31, 32, 32, 32, 32];
        check_bit_lanes(bit, a, per_quad);
        // Varying counts within one quad exercise per-lane shifts.
        let varying = [0, 1, 2, 3, 4, 5, 31, 32, 7, 8, 9, 10, 11, 12, 13, 14];
        check_bit_lanes(bit, a, varying);
    }
    // Exceptional shift counts in the right operand stay raw words too.
    let safe_a = [6u32; 16];
    let bad_b = [
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        1,
        0x7FC0_0000,
        0x7F80_0000,
        0xFF80_0000,
        0x1234_5678,
    ];
    check_bit_lanes(BitOp::Xor, safe_a, bad_b);
    check_bit_lanes(BitOp::Shl, safe_a, bad_b);
}

#[test]
fn bitwise_conversion_matches_scalar_across_exponents() {
    let mut state = 0x1234_5678u32;
    for _ in 0..64 {
        let mut vals = [0u32; 16];
        for v in &mut vals {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v = state;
        }
        check_bit_lanes(BitOp::Xor, vals, [0; 16]);
        check_bit_lanes(BitOp::And, vals, [0x7FFF_FFFF; 16]);
    }
}

#[test]
fn bit_cast_is_raw_identity() {
    let edge_bits: [u32; 16] = [
        0x7FC0_1234,
        0xFFC0_5678,
        0x0000_0001,
        0x8000_0000,
        0x7F80_0000,
        0xFF80_0000,
        0xFFFF_FFFF,
        0x0000_0000,
        0x3F80_0000,
        0xBF80_0000,
        0x7F7F_FFFF,
        0xDEAD_BEEF,
        0x8000_0001,
        0x0000_00FF,
        0x7FA0_0000,
        0xFFA0_0000,
    ];
    let mut initial = [Lane16::zero(); FAST_REG_CAP];
    initial[0] = Lane16::from_array(edge_bits.map(f32::from_bits));
    for kind in [BitCast::FloatToInt, BitCast::FloatToUint, BitCast::ToFloat] {
        let op = Op::BitCast {
            dst: 1,
            src: 0,
            kind,
        };
        let (fast, slow) = run_both(op, &initial, Lane16::all_ones());
        assert_eq!(fast[1].to_u32_array(), edge_bits, "{kind:?} on FastRegs");
        assert_eq!(slow[1].to_u32_array(), edge_bits, "{kind:?} on SliceRegs");
    }
}

#[test]
fn boolean_mask_ops_keep_their_raw_bits() {
    // Negative control: `Op::And`/`Op::Or` are lane masks over f32 bits, not integer ops.
    let (fast, slow) = bit_op_both(Op::And { dst: 1, a: 0, b: 4 }, 6.0, 3.0);
    assert_eq!(fast.to_array(), [3.0; 16], "0x40C00000 & 0x40400000");
    assert_eq!(slow.to_array(), [3.0; 16]);
    let (fast, slow) = bit_op_both(Op::Or { dst: 1, a: 0, b: 4 }, 6.0, 3.0);
    assert_eq!(fast.to_array(), [6.0; 16], "0x40C00000 | 0x40400000");
    assert_eq!(slow.to_array(), [6.0; 16]);
}

/// Runs one raw integer op on r0/r4 through the wide interpreter, returning r1.
fn int_slow(op: Op, a: Lane16, b: Lane16) -> Lane16 {
    let mut regs = [Lane16::zero(); FAST_REG_CAP];
    regs[0] = a;
    regs[4] = b;
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs = Outs {
        vert: None,
        frag: Some(&mut frag),
    };
    let mut masks = LaneMasks::new();
    let _ = run_slow(
        SliceRegs(&mut regs),
        &mut masks,
        &ctx,
        &mut outs,
        &[op],
        Lane16::all_ones(),
    );
    regs[1]
}

fn int_bin_ref(op: IntBinOp, x: u32, y: u32) -> u32 {
    let (sx, sy) = (x as i32, y as i32);
    let mask = |v: bool| if v { u32::MAX } else { 0 };
    match op {
        IntBinOp::Add => sx.wrapping_add(sy) as u32,
        IntBinOp::Sub => sx.wrapping_sub(sy) as u32,
        IntBinOp::Mul => sx.wrapping_mul(sy) as u32,
        IntBinOp::DivS => {
            if sy == 0 {
                0
            } else {
                sx.wrapping_div(sy) as u32
            }
        }
        IntBinOp::DivU => x.checked_div(y).unwrap_or(0),
        IntBinOp::RemS => {
            if sy == 0 {
                0
            } else {
                sx.wrapping_rem(sy) as u32
            }
        }
        IntBinOp::RemU => x.checked_rem(y).unwrap_or(0),
        IntBinOp::MinS => sx.min(sy) as u32,
        IntBinOp::MaxS => sx.max(sy) as u32,
        IntBinOp::MinU => x.min(y),
        IntBinOp::MaxU => x.max(y),
        IntBinOp::Eq => mask(x == y),
        IntBinOp::Ne => mask(x != y),
        IntBinOp::LtS => mask(sx < sy),
        IntBinOp::LeS => mask(sx <= sy),
        IntBinOp::GtS => mask(sx > sy),
        IntBinOp::GeS => mask(sx >= sy),
        IntBinOp::LtU => mask(x < y),
        IntBinOp::LeU => mask(x <= y),
        IntBinOp::GtU => mask(x > y),
        IntBinOp::GeU => mask(x >= y),
    }
}

fn int_un_ref(op: IntUnOp, x: u32) -> u32 {
    let sx = x as i32;
    match op {
        IntUnOp::Neg => sx.wrapping_neg() as u32,
        IntUnOp::AbsS => sx.wrapping_abs() as u32,
        IntUnOp::SignS => {
            if sx > 0 {
                1
            } else if sx < 0 {
                u32::MAX
            } else {
                0
            }
        }
        IntUnOp::BitNot => !x,
        IntUnOp::IntToFloat => (sx as f32).to_bits(),
        IntUnOp::UintToFloat => (x as f32).to_bits(),
        IntUnOp::FloatToInt => (f32::from_bits(x) as i32) as u32,
        IntUnOp::FloatToUint => f32::from_bits(x) as u32,
        IntUnOp::IntToBool => {
            if x != 0 {
                u32::MAX
            } else {
                0
            }
        }
        IntUnOp::BoolToInt => u32::from(x != 0),
    }
}

#[test]
fn int_bin_ops_match_raw_scalar_semantics() {
    let a_bits: [u32; 16] = [
        0x0000_0000,
        0x0000_0001,
        0xffff_ffff,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_fff9,
        0x0000_0007,
        0x0000_0006,
        0x8000_0000,
        0x7fff_ffff,
        0x1234_5678,
        0xdead_beef,
        0x0000_0003,
        0xffff_fffd,
        0x4000_0000,
        0xc000_0000,
    ];
    let b_bits: [u32; 16] = [
        0x0000_0001,
        0xffff_ffff,
        0x0000_0001,
        0x0000_0001,
        0xffff_ffff,
        0x0000_0002,
        0x0000_0003,
        0x0000_0002,
        0x0000_0002,
        0x8000_0000,
        0x0000_0000,
        0x1111_1111,
        0x0000_0002,
        0x0000_0002,
        0x8000_0000,
        0x4000_0000,
    ];
    let a = Lane16::from_array(a_bits.map(f32::from_bits));
    let b = Lane16::from_array(b_bits.map(f32::from_bits));
    for op in [
        IntBinOp::Add,
        IntBinOp::Sub,
        IntBinOp::Mul,
        IntBinOp::DivS,
        IntBinOp::DivU,
        IntBinOp::RemS,
        IntBinOp::RemU,
        IntBinOp::MinS,
        IntBinOp::MaxS,
        IntBinOp::MinU,
        IntBinOp::MaxU,
        IntBinOp::Eq,
        IntBinOp::Ne,
        IntBinOp::LtS,
        IntBinOp::LeS,
        IntBinOp::GtS,
        IntBinOp::GeS,
        IntBinOp::LtU,
        IntBinOp::LeU,
        IntBinOp::GtU,
        IntBinOp::GeU,
    ] {
        let got = int_slow(
            Op::IntBin {
                dst: 1,
                op,
                a: 0,
                b: 4,
            },
            a,
            b,
        );
        let want = core::array::from_fn(|i| int_bin_ref(op, a_bits[i], b_bits[i]));
        assert_eq!(got.to_u32_array(), want, "{op:?}");
    }
}

#[test]
fn int_un_ops_match_raw_scalar_semantics() {
    let src_bits: [u32; 16] = [
        0x0000_0000,
        0x0000_0001,
        0xffff_ffff,
        0x7fff_ffff,
        0x8000_0000,
        0x0000_0007,
        0xffff_fff9,
        0x3fc0_0000,
        0xc020_0000,
        0x4f00_0000,
        0xcf00_0000,
        0x4f80_0000,
        0x7f80_0000,
        0xff80_0000,
        0x7fc0_1234,
        0xdead_beef,
    ];
    let src = Lane16::from_array(src_bits.map(f32::from_bits));
    for op in [
        IntUnOp::Neg,
        IntUnOp::AbsS,
        IntUnOp::SignS,
        IntUnOp::BitNot,
        IntUnOp::IntToFloat,
        IntUnOp::UintToFloat,
        IntUnOp::FloatToInt,
        IntUnOp::FloatToUint,
        IntUnOp::IntToBool,
        IntUnOp::BoolToInt,
    ] {
        let got = int_slow(Op::IntUn { dst: 1, op, src: 0 }, src, Lane16::zero());
        let want = core::array::from_fn(|i| int_un_ref(op, src_bits[i]));
        assert_eq!(got.to_u32_array(), want, "{op:?}");
    }
}

#[test]
fn int_ops_lower_to_fast_op_and_match_the_wide_interpreter() {
    let mut out = Vec::new();
    assert!(fast_op::compile(
        &[Op::IntBin {
            dst: 1,
            op: IntBinOp::Add,
            a: 0,
            b: 4
        }],
        &mut out
    ));
    assert!(fast_op::compile(
        &[Op::IntUn {
            dst: 1,
            op: IntUnOp::Neg,
            src: 0
        }],
        &mut out
    ));
    let shader = shader(
        vec![
            Op::IntBin {
                dst: 2,
                op: IntBinOp::Add,
                a: 0,
                b: 1,
            },
            Op::IntUn {
                dst: 3,
                op: IntUnOp::Neg,
                src: 2,
            },
            Op::StoreOutput { slot: 0, src: 2 },
            Op::StoreOutput { slot: 1, src: 3 },
        ],
        4,
        vec![(0, f32::from_bits(0x7fff_ffff)), (1, f32::from_bits(1))],
    );
    let (out, alive) = run_fragment(&shader, &[], Lane16::all_ones());
    assert_eq!(out[0][0].to_u32_array(), [0x8000_0000; 16]);
    assert_eq!(out[0][1].to_u32_array(), [0x8000_0000; 16]);
    assert_eq!(bits(alive), bits(Lane16::all_ones()));
}

#[test]
fn fast_cache_is_keyed_on_shader_id_not_the_ops_pointer() {
    let mut vm = ShaderVm::new();
    let unkeyed = shader(vec![Op::Mov { dst: 1, src: 0 }], 2, Vec::new());
    // A hand-built shader has id 0 and is never cached, so it always rebuilds.
    vm.sync_fast(&unkeyed);
    assert_eq!(vm.fast_key, None);
    vm.sync_fast(&unkeyed);
    assert_eq!(vm.fast_key, None);
    let mut keyed = unkeyed.clone();
    keyed.id = 7;
    vm.sync_fast(&keyed);
    assert_eq!(vm.fast_key, Some(7));
    // A different shader at the same allocation carries a different id and misses the cache.
    let mut other = keyed.clone();
    other.id = 8;
    vm.sync_fast(&other);
    assert_eq!(vm.fast_key, Some(8));
}

#[test]
fn hot_ops_encode_to_dedicated_tags_not_slow() {
    // `Log`/`Exp`/`Cross3`/`BitBin`, the rare-math set and the indexed loads each reach a
    // dedicated handler; only an indexed load whose fields do not fit stays generic.
    use super::fast_op::{compile, Tag};
    for op in [
        Op::Log { dst: 1, src: 0 },
        Op::Exp { dst: 1, src: 0 },
        Op::Tan { dst: 1, src: 0 },
        Op::Atan { dst: 1, src: 0 },
        Op::Sinh { dst: 1, src: 0 },
        Op::Cosh { dst: 1, src: 0 },
        Op::Cross3 { dst: 1, a: 0, b: 4 },
        Op::Mod { dst: 1, a: 0, b: 4 },
        Op::FloorMod { dst: 1, a: 0, b: 4 },
        Op::Sign { dst: 1, src: 0 },
        Op::Trunc { dst: 1, src: 0 },
        Op::Ceil { dst: 1, src: 0 },
        Op::Round { dst: 1, src: 0 },
        Op::BitBin {
            op: BitOp::And,
            dst: 1,
            a: 0,
            b: 4,
        },
        Op::LoadBuiltin { dst: 1, id: 0 },
        Op::VecLoadInput {
            dst: 1,
            slot: 0,
            count: 3,
        },
        Op::VecStoreOutput {
            src: 1,
            slot: 0,
            count: 3,
        },
    ] {
        let mut out = Vec::new();
        assert!(compile(&[op], &mut out), "{op:?} encodes");
        assert_ne!(
            out[0].tag(),
            Tag::Slow,
            "{op:?} must not take the cold detour"
        );
    }
    let mut out = Vec::new();
    let indexed = Op::LoadUniformIndexed {
        dst: 1,
        base: 0,
        idx: 2,
        stride: 1,
        len: 4,
    };
    assert!(compile(&[indexed], &mut out));
    assert_eq!(out[0].tag(), Tag::LoadUniformIndexed);
    let reg_indexed = Op::LoadRegIndexed {
        dst: 1,
        base: 0,
        idx: 2,
        stride: 1,
        len: 4,
    };
    assert!(compile(&[reg_indexed], &mut out));
    assert_eq!(out[0].tag(), Tag::LoadRegIndexed);
    // A length past one byte still falls back to the shared cold handler.
    let wide = Op::LoadUniformIndexed {
        dst: 1,
        base: 0,
        idx: 2,
        stride: 1,
        len: 300,
    };
    assert!(compile(&[wide], &mut out));
    assert_eq!(out[0].tag(), Tag::Slow);
}

#[test]
fn load_const_rematerializes_bit_exact_splats() {
    // A shader past the fast-path cap re-splats constants with `Op::LoadConst`; the result
    // must reproduce the pinned register's bits, NaN payload included, on both interpreters.
    let pool = [
        1.0f32.to_bits(),
        (-0.0f32).to_bits(),
        0x7FC0_1234,
        2.5f32.to_bits(),
    ];
    let ops = vec![
        Op::LoadConst { dst: 0, idx: 0 },
        Op::LoadConst { dst: 1, idx: 1 },
        Op::LoadConst { dst: 2, idx: 2 },
        Op::LoadConst { dst: 3, idx: 3 },
        // An index past the pool splats zero rather than panicking.
        Op::LoadConst { dst: 4, idx: 99 },
    ];
    let mut ops = ops;
    for slot in 0..5u16 {
        ops.push(Op::StoreOutput { slot, src: slot });
    }
    let mut fast = shader(ops, 8, Vec::new());
    fast.const_pool = pool.to_vec();
    // The same program past the register cap runs the wide interpreter.
    let mut slow = fast.clone();
    slow.num_regs = 300;
    let mut fast_out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut slow_out = fast_out;
    for (shader, out) in [(&fast, &mut fast_out), (&slow, &mut slow_out)] {
        let mut vm = ShaderVm::new();
        vm.init_draw(shader, &[], &NullSampler);
        vm.exec_fragment(
            shader,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            Lane16::all_ones(),
            out,
        );
    }
    let want: Vec<u32> = pool.iter().copied().chain([0]).collect();
    for (slot, want) in want.iter().enumerate() {
        for out in [&fast_out, &slow_out] {
            for (lane, got) in out_slot(out, slot).to_array().iter().enumerate() {
                assert_eq!(got.to_bits(), *want, "slot {slot} lane {lane}");
            }
        }
    }
}

#[test]
fn step_matches_ge_and_one_for_nan_edges() {
    // `Step`/`VecBinOp::Step`/`StepR` must agree bit for bit with the `Ge` + `And(1.0)`
    // lowering they replace, including a NaN edge, and must never swap edge and x.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 6, slot: 2 },
        Op::LoadInput { dst: 7, slot: 3 },
        // Scalar `step(edge = 6, x = 0)`.
        Op::Step {
            dst: 10,
            edge: 6,
            x: 0,
        },
        Op::Ge {
            dst: 20,
            a: 0,
            b: 6,
        },
        Op::And {
            dst: 30,
            a: 20,
            b: 5,
        },
        // `step(vec2 edge, vec2 x)`.
        Op::VecBin {
            op: VecBinOp::Step,
            count: 2,
            dst: 11,
            a: 6,
            b: 0,
        },
        Op::Ge {
            dst: 21,
            a: 0,
            b: 6,
        },
        Op::And {
            dst: 31,
            a: 21,
            b: 5,
        },
        Op::Ge {
            dst: 22,
            a: 1,
            b: 7,
        },
        Op::And {
            dst: 32,
            a: 22,
            b: 5,
        },
        // `step(float edge, vec2 x)`.
        Op::VecBinS {
            op: VecBinOp::StepR,
            count: 2,
            dst: 13,
            a: 0,
            s: 6,
        },
        Op::Ge {
            dst: 23,
            a: 0,
            b: 6,
        },
        Op::And {
            dst: 33,
            a: 23,
            b: 5,
        },
        Op::Ge {
            dst: 24,
            a: 1,
            b: 6,
        },
        Op::And {
            dst: 34,
            a: 24,
            b: 5,
        },
        // `step(vec2 edge, float x)`.
        Op::VecBinS {
            op: VecBinOp::Step,
            count: 2,
            dst: 15,
            a: 6,
            s: 0,
        },
        Op::Ge {
            dst: 25,
            a: 0,
            b: 6,
        },
        Op::And {
            dst: 35,
            a: 25,
            b: 5,
        },
        Op::Ge {
            dst: 26,
            a: 0,
            b: 7,
        },
        Op::And {
            dst: 36,
            a: 26,
            b: 5,
        },
    ];
    let mut ops = ops;
    for (slot, src) in (0u16..).zip([10u16, 11, 12, 13, 14, 15, 16]) {
        ops.push(Op::StoreOutput { slot, src });
    }
    for (slot, src) in (7u16..).zip([30u16, 31, 32, 33, 34, 35, 36]) {
        ops.push(Op::StoreOutput { slot, src });
    }
    let shader = shader(ops, 40, vec![(5, 1.0)]);
    let inputs = vec![
        lanes(|i| [f32::NAN, -2.0, -1.0, -0.0, 0.0, 1.0, 2.0, f32::INFINITY][i % 8]),
        lanes(|i| [f32::NAN, 3.0, -3.0, 0.5, 0.0, -0.0, 1.0, -1.0][i % 8]),
        lanes(|_| f32::NAN),
        lanes(|i| (i as f32) * 0.25 - 2.0),
    ];
    let mut out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut out,
    );
    // Slots 0..7 hold the fused forms, slots 7..14 the `Ge` + `And(1.0)` reference.
    for k in 0..7usize {
        assert_eq!(
            bits(out_slot(&out, k)),
            bits(out_slot(&out, 7 + k)),
            "channel {k}"
        );
    }
}

#[test]
fn fast_vector_encoding_rejects_register_wraparound() {
    let mut compiled = Vec::new();
    assert!(fast_op::compile(
        &[Op::VecMov {
            count: 2,
            dst: 254,
            src: 0
        }],
        &mut compiled
    ));
    assert!(fast_op::compile(
        &[Op::VecMov {
            count: 1,
            dst: 255,
            src: 0
        }],
        &mut compiled
    ));
    for op in [
        Op::VecMov {
            count: 2,
            dst: 255,
            src: 0,
        },
        Op::VecMov {
            count: 2,
            dst: 0,
            src: 255,
        },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 2,
            dst: 0,
            a: 255,
            b: 0,
        },
        Op::VecBin {
            op: VecBinOp::Add,
            count: 2,
            dst: 0,
            a: 0,
            b: 255,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count: 2,
            dst: 0,
            a: 0,
            s: 256,
        },
        Op::VecFmaddS {
            count: 2,
            dst: 0,
            a: 0,
            s: 0,
            c: 255,
        },
        Op::VecFmadd {
            count: 2,
            dst: 0,
            a: 0,
            b: 0,
            c: 255,
        },
        Op::VecSelect {
            count: 2,
            dst: 0,
            cond: 256,
            t: 0,
            f: 0,
        },
        Op::VecSelect {
            count: 2,
            dst: 0,
            cond: 0,
            t: 255,
            f: 0,
        },
        Op::VecSelect {
            count: 2,
            dst: 0,
            cond: 0,
            t: 0,
            f: 255,
        },
    ] {
        assert!(!fast_op::compile(&[op], &mut compiled), "{op:?}");
    }
}

#[test]
fn vertex_return_vec4_fills_up_to_four_output_slots_and_stops() {
    let shader = shader(
        vec![
            Op::ReturnVec4 { src: 4 },
            Op::StoreOutput { slot: 0, src: 0 },
        ],
        8,
        vec![(0, 9.0), (4, 0.25), (5, 0.5), (6, 0.75), (7, 1.0)],
    );
    let builtins = VertexBuiltins {
        vertex_id: Lane16::zero(),
        instance_id: Lane16::zero(),
    };
    // Three slots saturate the write; the trailing store must never run.
    let mut outputs = vec![Lane16::zero(); 3];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_vertex(&shader, &[], &NullSampler, &builtins, &[], &mut outputs);
    assert_eq!(outputs[0].to_array(), [0.25; 16]);
    assert_eq!(outputs[1].to_array(), [0.5; 16]);
    assert_eq!(outputs[2].to_array(), [0.75; 16]);
}

#[test]
fn vec_mov_keeps_the_sequential_write_order_for_overlapping_ranges() {
    // `dst = src + 1` propagates each fresh value into the next lane, as the loop did.
    let shader = shader(
        vec![
            Op::VecMov {
                count: 3,
                dst: 1,
                src: 0,
            },
            Op::StoreOutput { slot: 0, src: 1 },
            Op::StoreOutput { slot: 1, src: 2 },
            Op::StoreOutput { slot: 2, src: 3 },
        ],
        8,
        vec![(0, 2.0), (1, 5.0), (2, 6.0), (3, 7.0)],
    );
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &[],
        Lane16::all_ones(),
        &mut outputs,
    );
    for (slot, value) in outputs[0].iter().take(3).enumerate() {
        assert_eq!(value.to_array(), [2.0; 16], "slot {slot}");
    }
}

#[test]
fn vertex_stage_transforms_sixteen_vertices() {
    let shader = shader(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mul { dst: 1, a: 0, b: 2 },
            Op::StoreOutput { slot: 0, src: 1 },
            Op::LoadInput { dst: 3, slot: 1 },
            Op::StoreOutput { slot: 1, src: 3 },
        ],
        4,
        vec![(2, 2.0)],
    );
    let inputs = vec![lanes(|i| i as f32), lanes(|i| 100.0 + i as f32)];
    let mut outputs = vec![Lane16::zero(); 5];
    let builtins = VertexBuiltins {
        vertex_id: lanes(|i| i as f32),
        instance_id: lanes(|_| 7.0),
    };
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_vertex(&shader, &[], &NullSampler, &builtins, &inputs, &mut outputs);
    assert_eq!(outputs[0].to_array(), lanes(|i| i as f32 * 2.0).to_array());
    assert_eq!(outputs[1].to_array(), inputs[1].to_array());
    assert_eq!(outputs[2].to_array(), [0.0; 16]);
}

#[test]
fn derivatives_match_the_lane_helpers() {
    let shader = shader(
        vec![
            Op::LoadBuiltin {
                dst: 0,
                id: builtin_id::FRAG_COORD_X,
            },
            Op::DfDx { dst: 1, src: 0 },
            Op::DfDy { dst: 2, src: 0 },
            Op::Fwidth { dst: 3, src: 0 },
            Op::StoreOutput { slot: 0, src: 1 },
            Op::StoreOutput { slot: 1, src: 2 },
            Op::StoreOutput { slot: 2, src: 3 },
        ],
        4,
        Vec::new(),
    );
    let b = builtins();
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &b,
        &[],
        Lane16::all_ones(),
        &mut outputs,
    );
    assert_eq!(bits(outputs[0][0]), bits(b.frag_coord_x.dfdx()));
    assert_eq!(bits(outputs[0][1]), bits(b.frag_coord_x.dfdy()));
    assert_eq!(bits(outputs[0][2]), bits(b.frag_coord_x.fwidth()));
    assert_eq!(outputs[0][3].to_array(), [0.0; 16]);
}

/// The coarse `4x4` super-quad packs lane centres two pixels apart, so the half scale
/// turns `dFdx(gl_FragCoord.x)` back into the one-pixel derivative instead of `2.0`.
#[test]
fn deriv_scale_halves_coarse_super_quad_derivatives() {
    let shader = shader(
        vec![
            Op::LoadBuiltin {
                dst: 0,
                id: builtin_id::FRAG_COORD_X,
            },
            Op::LoadBuiltin {
                dst: 4,
                id: builtin_id::FRAG_COORD_Y,
            },
            Op::DfDx { dst: 1, src: 0 },
            Op::DfDy { dst: 2, src: 4 },
            Op::LoadInput { dst: 6, slot: 0 },
            Op::Fwidth { dst: 3, src: 6 },
            Op::StoreOutput { slot: 0, src: 1 },
            Op::StoreOutput { slot: 1, src: 2 },
            Op::StoreOutput { slot: 2, src: 3 },
        ],
        8,
        Vec::new(),
    );
    // Lane centres of one 4x4 super-quad: `x` and `y` step two pixels between lanes.
    let mut b = builtins();
    b.frag_coord_x = lanes(|i| 0.5 + ((i & 1) as f32) * 2.0);
    b.frag_coord_y = lanes(|i| 64.0 - 0.5 - (((i >> 1) & 1) as f32) * 2.0);
    // A varying that steps two in both directions, so `fwidth` spans four unscaled.
    let inputs = vec![lanes(|i| {
        ((i & 1) as f32) * 2.0 + (((i >> 1) & 1) as f32) * 2.0
    })];
    let render = |scale: f32| {
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.set_deriv_scale(scale);
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &b,
            &inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        outputs
    };
    // Negative control: the tight packing keeps the raw two-pixel difference.
    let raw = render(1.0);
    assert_eq!(raw[0][0].to_array(), [2.0; 16], "unscaled dFdx");
    assert_eq!(raw[0][1].to_array(), [2.0; 16], "unscaled dFdy");
    assert_eq!(raw[0][2].to_array(), [4.0; 16], "unscaled fwidth");
    let scaled = render(0.5);
    assert_eq!(
        scaled[0][0].to_array(),
        [1.0; 16],
        "dFdx(gl_FragCoord.x) is one pixel"
    );
    assert_eq!(
        scaled[0][1].to_array(),
        [1.0; 16],
        "dFdy(gl_FragCoord.y) is one pixel"
    );
    assert_eq!(
        scaled[0][2].to_array(),
        [2.0; 16],
        "fwidth spans one pixel each way"
    );
}

#[test]
fn discard_retires_partial_lanes_and_returns_the_survivors() {
    // if (fx < 8.5) discard; out = color;
    let shader = shader(
        vec![
            Op::LoadBuiltin {
                dst: 0,
                id: builtin_id::FRAG_COORD_X,
            },
            Op::Lt {
                dst: 10,
                a: 0,
                b: 11,
            },
            Op::MaskPush { cond: 10, skip: 3 },
            Op::Discard,
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 21 },
            Op::StoreOutput { slot: 2, src: 22 },
            Op::StoreOutput { slot: 3, src: 23 },
        ],
        24,
        vec![(11, 8.5), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
    );
    let active = Lane16([
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::mask_from_bools([false, false, true, true]),
        Lane4::all_ones(),
        Lane4::mask_from_bools([true, true, false, false]),
    ]);
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    let alive = vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &[],
        active,
        &mut outputs,
    );
    let alive_bits = bits(alive);
    let active_bits = bits(active);
    let fx = builtins().frag_coord_x.to_array();
    for lane in 0..16 {
        let discarded = active_bits[lane] != 0 && fx[lane] < 8.5;
        assert_eq!(alive_bits[lane] != 0, !discarded, "lane {lane}");
    }
    // Every surviving lane sees the constant color.
    assert_eq!(outputs[0][0].to_array()[9], 0.25);
    assert_eq!(outputs[0][3].to_array()[9], 1.0);
}

#[test]
fn return_vec4_writes_the_primary_output_and_stops() {
    let shader = shader(
        vec![
            Op::ReturnVec4 { src: 20 },
            Op::StoreOutput { slot: 0, src: 0 },
        ],
        24,
        vec![(0, 9.0), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
    );
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    let alive = vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &[],
        Lane16::all_ones(),
        &mut outputs,
    );
    assert_eq!(bits(alive), [u32::MAX; 16]);
    assert_eq!(outputs[0][0].to_array(), [0.25; 16]);
    assert_eq!(outputs[0][3].to_array(), [1.0; 16]);
    // The op after the return never ran.
    assert_eq!(outputs[0][0].to_array()[0], 0.25);
}

fn vec_ops() -> Vec<Op> {
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
        Op::LoadInput { dst: 3, slot: 3 },
        Op::LoadInput { dst: 4, slot: 4 },
        Op::LoadInput { dst: 5, slot: 5 },
        Op::LoadInput { dst: 7, slot: 6 },
        Op::Lt {
            dst: 8,
            a: 7,
            b: 20,
        },
        Op::VecSelect {
            count: 3,
            dst: 10,
            cond: 8,
            t: 0,
            f: 1,
        },
        Op::VecFmadd {
            count: 3,
            dst: 13,
            a: 0,
            b: 1,
            c: 2,
        },
        Op::VecFmsubS {
            count: 3,
            dst: 16,
            a: 0,
            s: 6,
            c: 2,
        },
    ];
    for (slot, src) in [
        (0u16, 10u16),
        (1, 11),
        (2, 12),
        (4, 13),
        (5, 14),
        (6, 15),
        (8, 16),
        (9, 17),
        (10, 18),
    ] {
        ops.push(Op::StoreOutput { slot, src });
    }
    ops
}

fn vec_inputs() -> Vec<Lane16> {
    vec![
        lanes(|i| i as f32),
        lanes(|i| 100.0 + i as f32),
        lanes(|i| 0.5 * i as f32 - 3.0),
        lanes(|i| (i as f32).sqrt()),
        lanes(|i| 2.0 - 0.125 * i as f32),
        lanes(|i| (i * i) as f32 * 0.01),
        lanes(|i| i as f32),
    ]
}

#[test]
fn vec_select_fmadd_fmsub_are_lane_exact() {
    let shader = shader(vec_ops(), 32, vec![(6, 0.25), (20, 8.0)]);
    let inputs = vec_inputs();
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    let alive = vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut outputs,
    );
    assert_eq!(bits(alive), [u32::MAX; 16]);
    let cond = inputs[6].lt(Lane16::splat_f32(8.0));
    let s = Lane16::splat_f32(0.25);
    for l in 0..3usize {
        let selected = Lane16::select(cond, inputs[l], inputs[l + 1]);
        assert_eq!(bits(outputs[0][l]), bits(selected), "select {l}");
        let fused = inputs[l].mul_add(inputs[l + 1], inputs[l + 2]);
        assert_eq!(bits(outputs[1][l]), bits(fused), "fmadd {l}");
        let scaled = inputs[l].mul_sub(s, inputs[l + 2]);
        assert_eq!(bits(outputs[2][l]), bits(scaled), "fmsubS {l}");
    }
}

#[test]
fn fast_and_slice_register_paths_agree() {
    let inputs = vec_inputs();
    let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let fast_shader = shader(vec_ops(), 32, vec![(6, 0.25), (20, 8.0)]);
    let slow_shader = shader(vec_ops(), 300, vec![(6, 0.25), (20, 8.0)]);
    let mut vm = ShaderVm::new();
    vm.init_draw(&fast_shader, &[], &NullSampler);
    let fast_alive = vm.exec_fragment(
        &fast_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut fast,
    );
    let mut vm = ShaderVm::new();
    vm.init_draw(&slow_shader, &[], &NullSampler);
    let slow_alive = vm.exec_fragment(
        &slow_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut slow,
    );
    assert_eq!(bits(fast_alive), bits(slow_alive));
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(
                bits(fast[slot][lane]),
                bits(slow[slot][lane]),
                "slot {slot} lane {lane}"
            );
        }
    }
    // Both paths really executed the vector ops.
    assert_ne!(bits(fast[0][0]), [0u32; 16]);
}

#[test]
fn divergent_return_vec4_stops_after_both_branches() {
    // if (x < 8) return a; else return b; the trailing stores must never run.
    let shader = shader(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::IfCmp {
                op: CmpOp::Lt,
                a: 0,
                b: 1,
                skip: 3,
            },
            Op::ReturnVec4 { src: 10 },
            Op::MaskElse { skip: 5 },
            Op::ReturnVec4 { src: 20 },
            Op::MaskPop,
            Op::StoreOutput { slot: 4, src: 30 },
            Op::StoreOutput { slot: 5, src: 31 },
        ],
        32,
        vec![
            (1, 8.0),
            (10, 0.25),
            (11, 0.5),
            (12, 0.75),
            (13, 1.0),
            (20, 2.0),
            (21, 3.0),
            (22, 4.0),
            (23, 5.0),
            (30, 6.0),
            (31, 7.0),
        ],
    );
    let inputs = vec![lanes(|i| i as f32)];
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    let alive = vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut outputs,
    );
    assert_eq!(bits(alive), [u32::MAX; 16]);
    let cond = inputs[0].lt(Lane16::splat_f32(8.0));
    for (c, slot) in outputs[0].iter().enumerate() {
        let taken = Lane16::splat_f32(0.25 * (c as f32 + 1.0));
        let other = Lane16::splat_f32(2.0 + c as f32);
        assert_eq!(
            bits(*slot),
            bits(Lane16::select(cond, taken, other)),
            "channel {c}"
        );
    }
    // Both halves returned, so the interpreter stopped before the trailing stores.
    assert_eq!(bits(outputs[1][0]), [0u32; 16]);
    assert_eq!(bits(outputs[1][1]), [0u32; 16]);
}

#[test]
fn inactive_quads_skip_transcendental_work() {
    // Sin/Cos/SinCos/Exp/Pow write only the quads that are active in this batch.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Sin { dst: 1, src: 0 },
        Op::Cos { dst: 2, src: 0 },
        Op::SinCos {
            dst_sin: 3,
            dst_cos: 4,
            src: 0,
        },
        Op::Exp { dst: 5, src: 0 },
        Op::Pow { dst: 6, a: 0, b: 7 },
    ];
    ops.extend((0..6u16).map(|c| Op::StoreOutput {
        slot: c,
        src: 1 + c,
    }));
    let work_shader = shader(ops, 8, vec![(7, 2.0)]);
    let stores = shader(
        (0..6u16)
            .map(|c| Op::StoreOutput {
                slot: c,
                src: 1 + c,
            })
            .collect(),
        8,
        Vec::new(),
    );
    let inputs = vec![lanes(|i| 0.25 * i as f32 - 2.0)];
    let only_even = Lane16([
        Lane4::all_ones(),
        Lane4::zero(),
        Lane4::all_ones(),
        Lane4::zero(),
    ]);
    let only_odd = Lane16::all_ones().andnot(only_even);
    let mut vm = ShaderVm::new();
    vm.init_draw(&work_shader, &[], &NullSampler);
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    vm.exec_fragment(
        &work_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        only_even,
        &mut outputs,
    );
    // A second batch reads the registers the first one left, for the quads it never touched.
    vm.exec_fragment(
        &stores,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        only_odd,
        &mut outputs,
    );
    let skipped = [0u32; 16];
    for slot in 0..6usize {
        let got = out_slot(&outputs, slot).to_array();
        for lane in [4usize, 5, 6, 7, 12, 13, 14, 15] {
            assert_eq!(
                got[lane].to_bits(),
                skipped[lane],
                "slot {slot} lane {lane}"
            );
        }
    }
    // The active quads really did compute, and their values survive the second batch.
    let mut vm = ShaderVm::new();
    vm.init_draw(&work_shader, &[], &NullSampler);
    let mut full = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    vm.exec_fragment(
        &work_shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut full,
    );
    let x = inputs[0].to_array();
    let sin = out_slot(&full, 0).to_array();
    let exp = out_slot(&full, 4).to_array();
    for (lane, xv) in x.iter().enumerate() {
        assert_eq!(sin[lane], xv.sin(), "sin lane {lane}");
        assert_eq!(exp[lane], xv.exp(), "exp lane {lane}");
    }
}

#[test]
fn unary_transcendentals_match_edges_and_partial_masks() {
    let edge_input = Lane16::from_array([
        -0.0,
        0.0,
        -1.0,
        1.0,
        -0.5,
        0.5,
        2.5,
        -2.5,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NAN,
        100.0,
        65_536.0,
        65_537.0,
        -65_537.0,
        1.0e6,
    ]);
    let in_range = lanes(|i| (i as f32 - 8.0) * 0.75);
    let one_out = lanes(|i| if i == 15 { 70_000.0 } else { 0.25 * i as f32 });
    let partial = Lane16([
        Lane4::all_ones(),
        Lane4::zero(),
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::zero(),
    ]);
    let ops = [
        Op::Sin { dst: 1, src: 0 },
        Op::Cos { dst: 1, src: 0 },
        Op::Exp { dst: 1, src: 0 },
        Op::Exp2 { dst: 1, src: 0 },
        Op::Log { dst: 1, src: 0 },
        Op::Log2 { dst: 1, src: 0 },
    ];
    for (label, input) in [
        ("edges", edge_input),
        ("range", in_range),
        ("one_out", one_out),
    ] {
        let initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
            if r == 0 {
                input
            } else {
                lanes(|i| (r * 16 + i) as f32 + 0.5)
            }
        });
        for op in ops {
            let (full_fast, full_slow) = run_both(op, &initial, Lane16::all_ones());
            assert_eq!(
                bits(full_fast[1]),
                bits(full_slow[1]),
                "{label} {op:?} full"
            );
            for active in [partial, Lane16::zero()] {
                let (fast, slow) = run_both(op, &initial, active);
                for r in [0usize, 1usize] {
                    assert_eq!(
                        bits(fast[r]),
                        bits(slow[r]),
                        "{label} {op:?} active {:?}",
                        bits(active)
                    );
                }
                for q in 0..4usize {
                    let want = if active.0[q].mask_any() {
                        full_fast[1].0[q]
                    } else {
                        initial[1].0[q]
                    };
                    assert_eq!(
                        fast[1].0[q].to_bits(),
                        want.to_bits(),
                        "{label} {op:?} quad {q}"
                    );
                }
            }
        }
    }
    let initial: [Lane16; FAST_REG_CAP] =
        core::array::from_fn(|r| if r == 0 { edge_input } else { Lane16::zero() });
    let (sin, _) = run_both(Op::Sin { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let (cos, _) = run_both(Op::Cos { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let (exp, _) = run_both(Op::Exp { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let (exp2, _) = run_both(Op::Exp2 { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let (log, _) = run_both(Op::Log { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let (log2, _) = run_both(Op::Log2 { dst: 1, src: 0 }, &initial, Lane16::all_ones());
    let lane = |reg: &[Lane16; FAST_REG_CAP], i: usize| reg[1].to_array()[i];
    assert_eq!(lane(&sin, 0).to_bits(), (-0.0f32).to_bits());
    assert_eq!(lane(&sin, 1).to_bits(), 0.0f32.to_bits());
    for i in [8usize, 9, 10] {
        assert!(lane(&sin, i).is_nan(), "sin edge {i}");
        assert!(lane(&cos, i).is_nan(), "cos edge {i}");
    }
    assert_eq!(lane(&cos, 0), 1.0);
    assert_eq!(lane(&exp, 8), f32::INFINITY);
    assert_eq!(lane(&exp, 9), 0.0);
    assert!(lane(&exp, 10).is_nan());
    assert_eq!(lane(&exp2, 8), f32::INFINITY);
    assert_eq!(lane(&exp2, 9), 0.0);
    assert!(lane(&exp2, 10).is_nan());
    assert_eq!(lane(&exp2, 15), f32::INFINITY);
    for i in [0usize, 1] {
        assert_eq!(lane(&log, i), f32::NEG_INFINITY);
        assert_eq!(lane(&log2, i), f32::NEG_INFINITY);
    }
    for i in [2usize, 4, 9] {
        assert!(lane(&log, i).is_nan(), "log negative {i}");
        assert!(lane(&log2, i).is_nan(), "log2 negative {i}");
    }
    assert_eq!(lane(&log, 8), f32::INFINITY);
    assert_eq!(lane(&log2, 8), f32::INFINITY);
    assert!(lane(&log, 10).is_nan());
    assert!(lane(&log2, 10).is_nan());
    assert!(lane(&log, 5) < 0.0 && lane(&log2, 5) < 0.0);
    for i in 0..16usize {
        let s = lane(&sin, i);
        let c = lane(&cos, i);
        if s.is_finite() {
            assert!(s.abs() <= 1.0, "sin lane {i}");
            assert!(c.is_finite() && c.abs() <= 1.0, "cos lane {i}");
        }
    }
}

#[test]
fn masked_clear_if_clears_only_active_condition_lanes() {
    let shader = shader(
        vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Gt { dst: 1, a: 0, b: 2 },
            Op::MaskedClearIf { dst: 3, cond: 1 },
            Op::StoreOutput { slot: 0, src: 3 },
        ],
        8,
        vec![(2, 0.0), (3, 0.5)],
    );
    let active = Lane16([
        Lane4::all_ones(),
        Lane4::zero(),
        Lane4::mask_from_bools([true, false, true, false]),
        Lane4::all_ones(),
    ]);
    let inputs = vec![lanes(|i| i as f32 - 7.5)];
    let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&shader, &[], &NullSampler);
    vm.exec_fragment(
        &shader,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        active,
        &mut outputs,
    );
    let got = outputs[0][0].to_array();
    let bits_active = bits(active);
    let bits_cond = bits(inputs[0].gt(Lane16::splat_f32(0.0)));
    for lane in 0..16usize {
        let expected = match (bits_active[lane] != 0, bits_cond[lane] != 0) {
            (false, _) => 0.0,
            (true, true) => 0.0,
            (true, false) => 0.5,
        };
        assert_eq!(got[lane], expected, "lane {lane}");
    }
}

#[test]
fn reduce_dot3_matches_the_scalar_max_of_dots() {
    for is_min in [false, true] {
        let (dir, base) = (0u16, 3u16);
        let mut ops: Vec<Op> = (0..12u16)
            .map(|r| Op::LoadInput { dst: r, slot: r })
            .collect();
        ops.push(Op::ReduceDot3 {
            dst: 20,
            dir,
            base,
            count: 3,
            is_min,
        });
        ops.push(Op::StoreOutput { slot: 0, src: 20 });
        let shader = shader(ops, 24, Vec::new());
        let inputs: Vec<Lane16> = (0..12)
            .map(|r: i32| lanes(move |i| ((i as i32 * 5 + r * 11) % 17) as f32 * 0.25 - 2.0))
            .collect();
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
        let got = outputs[0][0].to_array();
        for (lane, got_lane) in got.iter().enumerate() {
            let mut expected = if is_min {
                f32::INFINITY
            } else {
                f32::NEG_INFINITY
            };
            for k in 0..3usize {
                let d = (0..3)
                    .map(|c| {
                        inputs[c].to_array()[lane]
                            * inputs[base as usize + 3 * k + c].to_array()[lane]
                    })
                    .fold(0.0f32, |a, b| a + b);
                expected = if is_min {
                    expected.min(d)
                } else {
                    expected.max(d)
                };
            }
            assert_eq!(*got_lane, expected, "lane {lane} is_min {is_min}");
        }
    }
}

#[test]
fn arg_dot3_self_seeds_from_the_packed_base() {
    // `score == u16::MAX` seeds the search from the vec3 at `base` and scans `1..count`.
    let mut ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
    ];
    for k in 0..9u16 {
        ops.push(Op::LoadInput {
            dst: 3 + k,
            slot: 3 + k,
        });
    }
    ops.push(Op::ArgDot3 {
        dst: 20,
        dir: 0,
        base: 3,
        score: u16::MAX,
        count: 4,
        cmp: CmpOp::Gt,
    });
    for c in 0..3u16 {
        ops.push(Op::StoreOutput {
            slot: c,
            src: 20 + c,
        });
    }
    let seeded = shader(ops, 24, Vec::new());
    // The same search with an explicit seed vector and score, fed by a `Dot3`.
    let mut plain = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::LoadInput { dst: 2, slot: 2 },
    ];
    for k in 0..9u16 {
        plain.push(Op::LoadInput {
            dst: 3 + k,
            slot: 3 + k,
        });
    }
    plain.push(Op::Dot3 {
        dst: 19,
        a: 0,
        b: 3,
    });
    plain.push(Op::VecMov {
        count: 3,
        dst: 20,
        src: 3,
    });
    plain.push(Op::ArgDot3 {
        dst: 20,
        dir: 0,
        base: 6,
        score: 19,
        count: 3,
        cmp: CmpOp::Gt,
    });
    for c in 0..3u16 {
        plain.push(Op::StoreOutput {
            slot: c,
            src: 20 + c,
        });
    }
    let plain = shader(plain, 24, Vec::new());
    let inputs: Vec<Lane16> = (0..12)
        .map(|r: i32| lanes(move |i| ((i as i32 * 3 + r * 7) % 11) as f32 * 0.2 - 1.0))
        .collect();
    let mut a = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut b = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut vm = ShaderVm::new();
    vm.init_draw(&seeded, &[], &NullSampler);
    vm.exec_fragment(
        &seeded,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut a,
    );
    let mut vm = ShaderVm::new();
    vm.init_draw(&plain, &[], &NullSampler);
    vm.exec_fragment(
        &plain,
        &[],
        &NullSampler,
        &builtins(),
        &inputs,
        Lane16::all_ones(),
        &mut b,
    );
    for c in 0..3usize {
        assert_eq!(bits(a[0][c]), bits(b[0][c]), "channel {c}");
    }
}

#[test]
fn arg_dot3_overlap_fallback_matches_scalar_reference() {
    // Overlapping `dst` forces `exec_arg_dot3_checked`; strict `>` keeps the first of
    // equal-dot candidates, and dead quads keep their prior destination lanes.
    let dir = lanes(|i| 1.0 + (i as f32) * 0.25);
    let b0 = [
        lanes(|i| 1.0 + (i % 3) as f32),
        lanes(|i| 2.0 + (i % 5) as f32),
        lanes(|_| 3.0),
    ];
    let b1 = [b0[1], b0[0], b0[2]];
    let b2 = [lanes(|_| 4.0), lanes(|_| 5.0), lanes(|_| 6.0)];
    let b3 = [lanes(|_| 5.0), lanes(|_| 4.0), lanes(|_| 6.0)];
    let mut inputs = vec![dir; 3];
    inputs.extend(b0);
    inputs.extend(b1);
    inputs.extend(b2);
    inputs.extend(b3);
    let active = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
    for dst in [0u16, 2, 3, 5] {
        for count in [0u8, 1, 2, 4] {
            let mut ops: Vec<Op> = (0..inputs.len() as u16)
                .map(|r| Op::LoadInput { dst: r, slot: r })
                .collect();
            ops.push(Op::ArgDot3 {
                dst,
                dir: 0,
                base: 3,
                score: u16::MAX,
                count,
                cmp: CmpOp::Gt,
            });
            let (fast, slow) = run_ops_both(&ops, &inputs, active);
            for r in 0..inputs.len() {
                assert_eq!(
                    bits(fast[r]),
                    bits(slow[r]),
                    "dst={dst} count={count} reg={r}"
                );
            }
            for c in 0..3usize {
                let want = arg_reference(&inputs, 3, count, active, c).to_array();
                let got = fast[usize::from(dst) + c].to_array();
                let initial = inputs[usize::from(dst) + c].to_array();
                for lane in 0..16 {
                    let expected = if quad_live(active, lane) {
                        want[lane].to_bits()
                    } else {
                        initial[lane].to_bits()
                    };
                    assert_eq!(
                        got[lane].to_bits(),
                        expected,
                        "dst={dst} count={count} c={c} lane={lane}"
                    );
                }
            }
        }
    }
}

pub(super) fn out_slot(outputs: &[[Lane16; 4]; MAX_MRT_OUTPUTS], slot: usize) -> Lane16 {
    outputs[slot / 4][slot % 4]
}
