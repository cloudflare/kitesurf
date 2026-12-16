// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact 8-byte fast bytecode for the hot VM interpreter. When `num_regs <= FAST_REG_CAP` and
//! every jump target fits `u16`, each `Op` encodes as one `FastOp`: register operands are single
//! bytes (so the interpreter never masks them) and the hot ALU, dot3, compare, mask, loop and
//! return ops dispatch without re-reading `Op`; cold ops keep their `Op` in shared handlers.

use super::{
    activate, bit_bin_lanes, cross3_lanes, exec_arg_dot3_general, exec_binary_transcendental,
    exec_discard, exec_divergent_return, exec_rare_math, exec_reduce_dot3, exec_sample,
    exec_sample_lod_fast, exec_sincos, exec_slow_op, exec_texel_fetch_fast,
    exec_unary_transcendental, exec_vec_op, index_clamp, mask_from_nonzero, merge_frag_return,
    merge_sampled_window, push_depth, reflect3_lanes, scale_deriv, smoothstep_lanes, st, st_set,
    Ctx, FastRegs, LaneMasks, Outs, RegFile, FAST_REG_CAP, SELF_SEED_SCORE,
};
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{CmpOp, Op, VecBinOp, VecUnOp};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_abs, f32x4_add, f32x4_le, f32x4_mul, f32x4_nearest, f32x4_splat, f32x4_sub, i32x4_shl,
    v128, v128_xor,
};
#[cfg(all(
    target_arch = "wasm32",
    target_feature = "simd128",
    target_feature = "relaxed-simd"
))]
use core::arch::wasm32::f32x4_relaxed_madd;

/// Fast-opcode tag byte; `Slow` is the single escape hatch for cold ops. Kept as plain `u8`
/// constants so `run` dispatches on one shift of the packed word, not on unpacked fields.
pub(crate) struct Tag;

#[allow(non_upper_case_globals)]
impl Tag {
    pub(crate) const Slow: u8 = 0;
    pub(crate) const Sample: u8 = 1;
    pub(crate) const Sample2D: u8 = 2;
    pub(crate) const Sample2DLod: u8 = 3;
    pub(crate) const TexelFetch2D: u8 = 4;
    pub(crate) const RareMath: u8 = 5;
    pub(crate) const UnaryMath: u8 = 6;
    pub(crate) const SinCos: u8 = 7;
    pub(crate) const BinaryMath: u8 = 8;
    pub(crate) const BitBin: u8 = 9;
    pub(crate) const LoadBuiltin: u8 = 10;
    pub(crate) const LoadInput: u8 = 11;
    pub(crate) const StoreOutput: u8 = 12;
    pub(crate) const VecLoadInput: u8 = 13;
    pub(crate) const VecStoreOutput: u8 = 14;
    pub(crate) const LoadConst: u8 = 15;
    pub(crate) const LoadUniformIndexed: u8 = 16;
    pub(crate) const LoadRegIndexed: u8 = 17;
    pub(crate) const Mov: u8 = 18;
    pub(crate) const Add: u8 = 19;
    pub(crate) const Sub: u8 = 20;
    pub(crate) const Mul: u8 = 21;
    pub(crate) const MulAdd: u8 = 22;
    pub(crate) const Div: u8 = 23;
    pub(crate) const Neg: u8 = 24;
    pub(crate) const Min: u8 = 25;
    pub(crate) const Max: u8 = 26;
    pub(crate) const Clamp: u8 = 27;
    pub(crate) const Sqrt: u8 = 28;
    pub(crate) const Rsqrt: u8 = 29;
    pub(crate) const Abs: u8 = 30;
    pub(crate) const Floor: u8 = 31;
    pub(crate) const Fract: u8 = 32;
    pub(crate) const Dot3: u8 = 33;
    pub(crate) const ArgDot3: u8 = 34;
    pub(crate) const ReduceDot3: u8 = 35;
    pub(crate) const Norm3: u8 = 36;
    pub(crate) const VecMov: u8 = 37;
    pub(crate) const VecMaskedMov: u8 = 38;
    pub(crate) const VecBin: u8 = 39;
    pub(crate) const VecBinS: u8 = 40;
    pub(crate) const VecUn: u8 = 41;
    pub(crate) const VecFmaddS: u8 = 42;
    pub(crate) const VecMaskedFmaddS: u8 = 43;
    pub(crate) const VecFmadd: u8 = 44;
    pub(crate) const VecFmsubS: u8 = 45;
    pub(crate) const VecSelect: u8 = 46;
    pub(crate) const Lt: u8 = 47;
    pub(crate) const Le: u8 = 48;
    pub(crate) const Gt: u8 = 49;
    pub(crate) const Ge: u8 = 50;
    pub(crate) const Eq: u8 = 51;
    pub(crate) const Ne: u8 = 52;
    pub(crate) const Step: u8 = 53;
    pub(crate) const And: u8 = 54;
    pub(crate) const Or: u8 = 55;
    pub(crate) const Not: u8 = 56;
    pub(crate) const Select: u8 = 57;
    pub(crate) const MaskedMov: u8 = 58;
    pub(crate) const MaskedAdd: u8 = 59;
    pub(crate) const MaskedSub: u8 = 60;
    pub(crate) const MaskedMul: u8 = 61;
    pub(crate) const MaskedMulAdd: u8 = 62;
    pub(crate) const MaskedClearIf: u8 = 63;
    pub(crate) const Jump: u8 = 64;
    pub(crate) const LoopPush: u8 = 65;
    pub(crate) const LoopLt: u8 = 66;
    pub(crate) const LoopLtAnd: u8 = 67;
    pub(crate) const LoopEnd: u8 = 68;
    pub(crate) const MaskPush: u8 = 69;
    pub(crate) const IfCmp: u8 = 70;
    pub(crate) const MaskElse: u8 = 71;
    pub(crate) const MaskPop: u8 = 72;
    pub(crate) const ExitIf: u8 = 73;
    pub(crate) const ExitIfCmp: u8 = 74;
    pub(crate) const EndIfExit: u8 = 75;
    pub(crate) const ReturnVec4: u8 = 76;
    pub(crate) const Discard: u8 = 77;
    pub(crate) const VecMixS: u8 = 78;
    pub(crate) const VecClampS: u8 = 79;
    pub(crate) const UniformSpan: u8 = 80;
    pub(crate) const Smoothstep: u8 = 81;
    pub(crate) const Reflect3: u8 = 82;
    pub(crate) const Cross3: u8 = 83;
    pub(crate) const MulFract: u8 = 84;
    pub(crate) const SubMulAdd: u8 = 85;
    pub(crate) const MulAddUnary: u8 = 86;
    pub(crate) const SubMul: u8 = 87;
    pub(crate) const MulMaskedMulAdd: u8 = 88;
    pub(crate) const MaskedAddMaskedMulAdd: u8 = 89;
    pub(crate) const ArgDot3VecFmsub: u8 = 90;
    pub(crate) const IfCmpMov: u8 = 91;
    pub(crate) const MaskElseAdd: u8 = 92;
    pub(crate) const MulMax: u8 = 93;
    pub(crate) const EndIfExitMul: u8 = 94;
    pub(crate) const GtGt: u8 = 95;
    pub(crate) const OrMaskedClearIf: u8 = 96;
    pub(crate) const MaskPopMaskedAdd: u8 = 97;
    pub(crate) const MaskPopIfCmp: u8 = 98;
    pub(crate) const VecFmaddFloorFract: u8 = 99;
    pub(crate) const MulAddUnaryMulFract: u8 = 100;
    pub(crate) const AddMul: u8 = 101;
    pub(crate) const MaskPopMaskedAddLoopEnd: u8 = 102;
    pub(crate) const ArgDot3VecFmsub2: u8 = 103;
    pub(crate) const MaskElseAddPop: u8 = 104;
    pub(crate) const MaskedMov2: u8 = 105;
    pub(crate) const MulMulAdd: u8 = 106;
    pub(crate) const SubMax: u8 = 107;
    pub(crate) const SubMin: u8 = 108;
    pub(crate) const Mul2: u8 = 109;
    pub(crate) const MulAddMulAdd: u8 = 110;
    pub(crate) const MaskPushMov: u8 = 111;
    pub(crate) const MaskPushMov2: u8 = 112;
    pub(crate) const DivLt: u8 = 113;
    pub(crate) const MaxMin: u8 = 114;
    pub(crate) const MulMulAddExitVecBin2: u8 = 115;
    pub(crate) const Deriv: u8 = 116;
    pub(crate) const SubMulAddFast: u8 = 117;
    pub(crate) const MaskedAddMaskPopMaskedAddLoopEnd: u8 = 118;
    pub(crate) const SubDivClamp: u8 = 119;
    pub(crate) const VecBinSMulSub: u8 = 120;
    pub(crate) const SubMulMaskedAddChain: u8 = 121;
    pub(crate) const SqrtMulMulAdd: u8 = 122;
    pub(crate) const VecBinSMulMul: u8 = 123;
    pub(crate) const SubMulAddChain: u8 = 124;
    pub(crate) const VecBinSmoothU: u8 = 125;
    pub(crate) const ScalarSinChain: u8 = 126;
    pub(crate) const Sample2DShadow: u8 = 127;
    pub(crate) const VecBinSMulAddS: u8 = 128;
    pub(crate) const LoadInputStoreOutput: u8 = 129;
    pub(crate) const MulChain3: u8 = 130;
    pub(crate) const Vec3SubNorm3: u8 = 131;
    pub(crate) const VecLoadInputReturnVec4: u8 = 132;
    pub(crate) const VecBinNorm3: u8 = 133;
    pub(crate) const Dot3Max: u8 = 134;
    pub(crate) const Mod: u8 = 135;
    pub(crate) const FloorMod: u8 = 136;
    pub(crate) const Trunc: u8 = 137;
    pub(crate) const SampleCubeLod: u8 = 138;
    pub(crate) const TextureSize2D: u8 = 139;
}

/// One packed instruction in a single `u64`: tag, five operand bytes, and a 16-bit immediate.
/// Every accessor is a shift, so the dispatch loop keeps one register live across the jump table.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastOp(u64);

const _: () = assert!(core::mem::size_of::<FastOp>() == 8);

impl FastOp {
    const fn new(tag: u8, a: u8, b: u8, c: u8, d: u8, e: u8, imm: u16) -> Self {
        Self(
            tag as u64
                | (a as u64) << 8
                | (b as u64) << 16
                | (c as u64) << 24
                | (d as u64) << 32
                | (e as u64) << 40
                | (imm as u64) << 48,
        )
    }

    #[inline(always)]
    pub(crate) fn tag(self) -> u8 {
        self.0 as u8
    }

    #[inline(always)]
    pub(super) fn a(self) -> u8 {
        (self.0 >> 8) as u8
    }

    #[inline(always)]
    pub(super) fn b(self) -> u8 {
        (self.0 >> 16) as u8
    }

    #[inline(always)]
    pub(super) fn c(self) -> u8 {
        (self.0 >> 24) as u8
    }

    #[inline(always)]
    pub(super) fn d(self) -> u8 {
        (self.0 >> 32) as u8
    }

    #[inline(always)]
    pub(super) fn e(self) -> u8 {
        (self.0 >> 40) as u8
    }

    #[inline(always)]
    pub(super) fn imm(self) -> u16 {
        (self.0 >> 48) as u16
    }

    #[inline(always)]
    pub(super) fn ra(self) -> u16 {
        u16::from(self.a())
    }

    #[inline(always)]
    pub(super) fn rb(self) -> u16 {
        u16::from(self.b())
    }

    #[inline(always)]
    pub(super) fn rc(self) -> u16 {
        u16::from(self.c())
    }

    #[inline(always)]
    pub(super) fn rd(self) -> u16 {
        u16::from(self.d())
    }

    #[inline(always)]
    pub(super) fn re(self) -> u16 {
        u16::from(self.e())
    }
}

/// A register operand, rejected when it does not fit one byte.
fn reg(r: u16) -> Option<u8> {
    if r <= u8::MAX as u16 {
        Some(r as u8)
    } else {
        None
    }
}

fn vec_reg(r: u16, count: u8) -> Option<u16> {
    if r < FAST_REG_CAP as u16 && r + u16::from(count) <= FAST_REG_CAP as u16 {
        Some(r)
    } else {
        None
    }
}

/// A jump/skip/exit target, rejected when it does not fit `u16`.
fn tgt(t: u32) -> Option<u16> {
    if t <= u16::MAX as u32 {
        Some(t as u16)
    } else {
        None
    }
}

/// Expands `body` for lanes `0..4` when `count <= 4`, else runs `fallback`. Vector op counts are
/// 2..=4 from vectorization, and the unrolled branches keep no `Lane16` live across a wasm loop
/// header (which V8 saves around its loop stack check).
macro_rules! unroll4 {
    ($count:expr, |$i:ident| $body:block, $fallback:block) => {{
        let count = $count;
        if count <= 4 {
            if count > 0 {
                let $i = 0u16;
                $body
            }
            if count > 1 {
                let $i = 1u16;
                $body
            }
            if count > 2 {
                let $i = 2u16;
                $body
            }
            if count > 3 {
                let $i = 3u16;
                $body
            }
        } else {
            $fallback
        }
    }};
}

/// Encodes one op; `None` means the program cannot use the fast bytecode.
#[allow(clippy::too_many_lines)]
fn encode(op: Op, idx: u16) -> Option<FastOp> {
    let rr = |tag, a: u16, b: u16, c: u16, d: u16, e: u16, imm: u16| {
        Some(FastOp::new(
            tag,
            reg(a)?,
            reg(b)?,
            reg(c)?,
            reg(d)?,
            reg(e)?,
            imm,
        ))
    };
    match op {
        Op::LoadBuiltin { dst, id } => rr(Tag::LoadBuiltin, dst, 0, 0, 0, 0, u16::from(id)),
        Op::LoadInput { dst, slot } => rr(Tag::LoadInput, dst, 0, 0, 0, 0, slot),
        Op::StoreOutput { slot, src } => rr(Tag::StoreOutput, src, 0, 0, 0, 0, slot),
        Op::VecLoadInput { dst, slot, count } => {
            // A slot past one byte or a register range past the fixed file stays on the wide path.
            if slot > u8::MAX as u16 || vec_reg(dst, count).is_none() {
                return Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx));
            }
            Some(FastOp::new(
                Tag::VecLoadInput,
                dst as u8,
                count,
                0,
                0,
                0,
                slot,
            ))
        }
        Op::VecStoreOutput { src, slot, count } => {
            if slot > u8::MAX as u16 || vec_reg(src, count).is_none() {
                return Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx));
            }
            Some(FastOp::new(
                Tag::VecStoreOutput,
                src as u8,
                count,
                0,
                0,
                0,
                slot,
            ))
        }
        Op::Sample2D { dst, sampler, u, v } => {
            // Pack the sampler and its two inputs when the output window fits one byte.
            if dst < FAST_REG_CAP as u16 - 3 && u < FAST_REG_CAP as u16 && v < FAST_REG_CAP as u16 {
                Some(FastOp::new(
                    Tag::Sample2D,
                    dst as u8,
                    u as u8,
                    v as u8,
                    sampler,
                    0,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::Sample2DLod {
            dst,
            sampler,
            u,
            v,
            lod,
        } => {
            // Same window rule as `Sample2D`: a direct write needs four free output registers.
            if dst < FAST_REG_CAP as u16 - 3
                && u < FAST_REG_CAP as u16
                && v < FAST_REG_CAP as u16
                && lod < FAST_REG_CAP as u16
            {
                Some(FastOp::new(
                    Tag::Sample2DLod,
                    dst as u8,
                    u as u8,
                    v as u8,
                    sampler,
                    lod as u8,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::TexelFetch2D {
            dst,
            sampler,
            x,
            y,
            lod,
        } => {
            if dst < FAST_REG_CAP as u16 - 3
                && x < FAST_REG_CAP as u16
                && y < FAST_REG_CAP as u16
                && lod < FAST_REG_CAP as u16
            {
                Some(FastOp::new(
                    Tag::TexelFetch2D,
                    dst as u8,
                    x as u8,
                    y as u8,
                    sampler,
                    lod as u8,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => {
            if dst < FAST_REG_CAP as u16
                && u < FAST_REG_CAP as u16
                && v < FAST_REG_CAP as u16
                && ref_z < FAST_REG_CAP as u16
            {
                Some(FastOp::new(
                    Tag::Sample2DShadow,
                    dst as u8,
                    u as u8,
                    v as u8,
                    ref_z as u8,
                    sampler,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::TextureSize2D { dst, sampler, lod } => {
            if dst < FAST_REG_CAP as u16 - 1 && lod < FAST_REG_CAP as u16 {
                Some(FastOp::new(
                    Tag::TextureSize2D,
                    dst as u8,
                    sampler,
                    lod as u8,
                    0,
                    0,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::SampleCubeLod {
            dst,
            sampler,
            dir,
            lod,
        } => {
            if dst < FAST_REG_CAP as u16 - 3
                && dir < FAST_REG_CAP as u16 - 2
                && lod < FAST_REG_CAP as u16
            {
                Some(FastOp::new(
                    Tag::SampleCubeLod,
                    dst as u8,
                    dir as u8,
                    lod as u8,
                    sampler,
                    0,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::SampleCube { .. } => Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx)),
        // The remaining W34 texture ops stay on the shared cold sampler path: they re-read their
        // wide op and never add a dispatch arm (or a register window) to the hot loop.
        Op::Sample2DArray { .. }
        | Op::Sample2DArrayLod { .. }
        | Op::Sample3D { .. }
        | Op::Sample3DLod { .. }
        | Op::TexelFetch2DArray { .. }
        | Op::TexelFetch3D { .. }
        | Op::TextureSize3D { .. } => Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx)),
        Op::DfDx { dst, src } => rr(Tag::Deriv, dst, src, 0, 0, 0, 0),
        Op::DfDy { dst, src } => rr(Tag::Deriv, dst, src, 1, 0, 0, 0),
        Op::Fwidth { dst, src } => rr(Tag::Deriv, dst, src, 2, 0, 0, 0),
        Op::Mod { dst, a, b } => match (reg(dst), reg(a), reg(b)) {
            (Some(d), Some(x), Some(y)) => Some(FastOp::new(Tag::Mod, d, x, y, 0, 0, 0)),
            _ => Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx)),
        },
        Op::FloorMod { dst, a, b } => match (reg(dst), reg(a), reg(b)) {
            (Some(d), Some(x), Some(y)) => Some(FastOp::new(Tag::FloorMod, d, x, y, 0, 0, 0)),
            _ => Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx)),
        },
        Op::Trunc { dst, src } => match (reg(dst), reg(src)) {
            (Some(d), Some(s)) => Some(FastOp::new(Tag::Trunc, d, s, 0, 0, 0, 0)),
            _ => Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx)),
        },
        Op::Sign { .. } | Op::Ceil { .. } | Op::Round { .. } => {
            Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx))
        }
        Op::Sin { dst, src } => rr(Tag::UnaryMath, dst, src, 0, 0, 0, 0),
        Op::Cos { dst, src } => rr(Tag::UnaryMath, dst, src, 1, 0, 0, 0),
        Op::Exp2 { dst, src } => rr(Tag::UnaryMath, dst, src, 2, 0, 0, 0),
        Op::Log2 { dst, src } => rr(Tag::UnaryMath, dst, src, 3, 0, 0, 0),
        Op::Asin { dst, src } => rr(Tag::UnaryMath, dst, src, 4, 0, 0, 0),
        Op::Acos { dst, src } => rr(Tag::UnaryMath, dst, src, 5, 0, 0, 0),
        Op::Tanh { dst, src } => rr(Tag::UnaryMath, dst, src, 6, 0, 0, 0),
        Op::Tan { dst, src } => rr(Tag::UnaryMath, dst, src, 7, 0, 0, 0),
        Op::Atan { dst, src } => rr(Tag::UnaryMath, dst, src, 8, 0, 0, 0),
        Op::Sinh { dst, src } => rr(Tag::UnaryMath, dst, src, 9, 0, 0, 0),
        Op::Cosh { dst, src } => rr(Tag::UnaryMath, dst, src, 10, 0, 0, 0),
        Op::Exp { dst, src } => rr(Tag::UnaryMath, dst, src, 11, 0, 0, 0),
        Op::Log { dst, src } => rr(Tag::UnaryMath, dst, src, 12, 0, 0, 0),
        Op::SinCos {
            dst_sin,
            dst_cos,
            src,
        } => rr(Tag::SinCos, dst_sin, dst_cos, src, 0, 0, 0),
        Op::Pow { dst, a, b } => rr(Tag::BinaryMath, dst, a, b, 0, 0, 0),
        Op::Atan2 { dst, y, x } => rr(Tag::BinaryMath, dst, y, x, 1, 0, 0),
        Op::BitBin { op, dst, a, b } => rr(Tag::BitBin, dst, a, b, u16::from(op as u8), 0, 0),
        // The whole-register bit intrinsics are rare: one shared cold handler keeps them off the
        // hot loop and out of the packed register windows.
        Op::BitUn { .. } | Op::BitfieldExtract { .. } | Op::BitfieldInsert { .. } => {
            Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx))
        }
        Op::Mov { dst, src } => rr(Tag::Mov, dst, src, 0, 0, 0, 0),
        Op::LoadConst { dst, idx } => rr(Tag::LoadConst, dst, 0, 0, 0, 0, idx),
        Op::LoadUniformIndexed {
            dst,
            base,
            idx: index,
            stride,
            len,
        } => match (reg(dst), reg(index), u8::try_from(len).ok()) {
            (Some(d), Some(i), Some(n)) => Some(FastOp::new(
                Tag::LoadUniformIndexed,
                d,
                i,
                stride,
                n,
                0,
                base,
            )),
            _ => Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx)),
        },
        Op::LoadRegIndexed {
            dst,
            base,
            idx: index,
            stride,
            len,
        } => match (reg(dst), reg(index), u8::try_from(len).ok()) {
            (Some(d), Some(i), Some(n)) => {
                Some(FastOp::new(Tag::LoadRegIndexed, d, i, stride, n, 0, base))
            }
            _ => Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx)),
        },
        Op::Add { dst, a, b } => rr(Tag::Add, dst, a, b, 0, 0, 0),
        Op::Sub { dst, a, b } => rr(Tag::Sub, dst, a, b, 0, 0, 0),
        Op::Mul { dst, a, b } => rr(Tag::Mul, dst, a, b, 0, 0, 0),
        Op::Div { dst, a, b } => rr(Tag::Div, dst, a, b, 0, 0, 0),
        Op::MulAdd { dst, a, b, c } => rr(Tag::MulAdd, dst, a, b, c, 0, 0),
        Op::Neg { dst, src } => rr(Tag::Neg, dst, src, 0, 0, 0, 0),
        Op::Min { dst, a, b } => rr(Tag::Min, dst, a, b, 0, 0, 0),
        Op::Max { dst, a, b } => rr(Tag::Max, dst, a, b, 0, 0, 0),
        Op::Clamp { dst, x, lo, hi } => rr(Tag::Clamp, dst, x, lo, hi, 0, 0),
        Op::Sqrt { dst, src } => rr(Tag::Sqrt, dst, src, 0, 0, 0, 0),
        Op::Rsqrt { dst, src } => rr(Tag::Rsqrt, dst, src, 0, 0, 0, 0),
        Op::Abs { dst, src } => rr(Tag::Abs, dst, src, 0, 0, 0, 0),
        Op::Floor { dst, src } => rr(Tag::Floor, dst, src, 0, 0, 0, 0),
        Op::Fract { dst, src } => rr(Tag::Fract, dst, src, 0, 0, 0, 0),
        Op::Dot3 { dst, a, b } => rr(Tag::Dot3, dst, a, b, 0, 0, 0),
        Op::Cross3 { dst, a, b } => {
            if vec_reg(dst, 3).is_some() && vec_reg(a, 3).is_some() && vec_reg(b, 3).is_some() {
                rr(Tag::Cross3, dst, a, b, 0, 0, 0)
            } else {
                Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::Reflect3 { dst, i, n } => {
            if vec_reg(dst, 3).is_some() && vec_reg(i, 3).is_some() && vec_reg(n, 3).is_some() {
                rr(Tag::Reflect3, dst, i, n, 0, 0, 0)
            } else {
                Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::Smoothstep {
            dst,
            x,
            e0,
            e1,
            count,
            flags,
        } => {
            let fits = |base: u16, bit: u8| -> bool {
                let end = if flags & bit != 0 {
                    base
                } else {
                    base.wrapping_add(u16::from(count) - 1)
                };
                base < FAST_REG_CAP as u16 && end < FAST_REG_CAP as u16
            };
            if vec_reg(dst, count).is_some() && fits(x, 0b100) && fits(e0, 0b1) && fits(e1, 0b10) {
                rr(
                    Tag::Smoothstep,
                    dst,
                    x,
                    e0,
                    e1,
                    u16::from(count),
                    u16::from(flags),
                )
            } else {
                Some(FastOp::new(Tag::RareMath, 0, 0, 0, 0, 0, idx))
            }
        }
        Op::ArgDot3 {
            dst,
            dir,
            base,
            score,
            count,
            cmp,
        } => {
            // Bit 7 of `e` marks a four-candidate scan whose destination avoids every source,
            // so the fast handler may store between candidates without changing the result.
            let disjoint = match (reg(dst), reg(dir), reg(base)) {
                (Some(d), Some(dr), Some(b)) => {
                    count == 4
                        && score == SELF_SEED_SCORE
                        && cmp == CmpOp::Gt
                        && dot3_disjoint(d, dr, b, 3, 12)
                }
                _ => false,
            };
            let e = (cmp as u16) | (u16::from(disjoint) << 7);
            rr(Tag::ArgDot3, dst, dir, base, u16::from(count), e, score)
        }
        Op::ReduceDot3 {
            dst,
            dir,
            base,
            count,
            is_min,
        } => {
            let disjoint = match (reg(dst), reg(dir), reg(base)) {
                (Some(d), Some(dr), Some(b)) => count == 4 && dot3_disjoint(d, dr, b, 1, 12),
                _ => false,
            };
            let e = u16::from(is_min) | (u16::from(disjoint) << 7);
            rr(Tag::ReduceDot3, dst, dir, base, u16::from(count), e, 0)
        }
        Op::Norm3 { dst, src } => rr(Tag::Norm3, dst, src, 0, 0, 0, 0),
        Op::VecMov { count, dst, src } => rr(
            Tag::VecMov,
            vec_reg(dst, count)?,
            vec_reg(src, count)?,
            0,
            u16::from(count),
            0,
            0,
        ),
        Op::VecMaskedMov { count, dst, src } => rr(
            Tag::VecMaskedMov,
            vec_reg(dst, count)?,
            vec_reg(src, count)?,
            0,
            u16::from(count),
            0,
            0,
        ),
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => rr(
            Tag::VecBin,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            vec_reg(b, count)?,
            u16::from(count),
            op as u16,
            0,
        ),
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => rr(
            Tag::VecBinS,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            s,
            u16::from(count),
            op as u16,
            0,
        ),
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => rr(
            Tag::VecUn,
            vec_reg(dst, count)?,
            vec_reg(src, count)?,
            0,
            u16::from(count),
            op as u16,
            0,
        ),
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => rr(
            Tag::VecFmaddS,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            s,
            vec_reg(c, count)?,
            u16::from(count),
            0,
        ),
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => rr(
            Tag::VecMaskedFmaddS,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            s,
            vec_reg(c, count)?,
            u16::from(count),
            0,
        ),
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => rr(
            Tag::VecFmadd,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            vec_reg(b, count)?,
            vec_reg(c, count)?,
            u16::from(count),
            0,
        ),
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => rr(
            Tag::VecFmsubS,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            s,
            vec_reg(c, count)?,
            u16::from(count),
            0,
        ),
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => rr(
            Tag::VecSelect,
            vec_reg(dst, count)?,
            cond,
            vec_reg(t, count)?,
            vec_reg(f, count)?,
            u16::from(count),
            0,
        ),
        // The fused `mix`/`clamp` forms keep every intermediate in Wasm `v128` locals.
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => rr(
            Tag::VecMixS,
            vec_reg(dst, count)?,
            vec_reg(a, count)?,
            vec_reg(b, count)?,
            t,
            u16::from(count),
            0,
        ),
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => rr(
            Tag::VecClampS,
            vec_reg(dst, count)?,
            vec_reg(src, count)?,
            lo,
            hi,
            u16::from(count),
            0,
        ),
        Op::Lt { dst, a, b } => rr(Tag::Lt, dst, a, b, 0, 0, 0),
        Op::Le { dst, a, b } => rr(Tag::Le, dst, a, b, 0, 0, 0),
        Op::Gt { dst, a, b } => rr(Tag::Gt, dst, a, b, 0, 0, 0),
        Op::Ge { dst, a, b } => rr(Tag::Ge, dst, a, b, 0, 0, 0),
        Op::Step { dst, edge, x } => rr(Tag::Step, dst, edge, x, 0, 0, 0),
        Op::Eq { dst, a, b } => rr(Tag::Eq, dst, a, b, 0, 0, 0),
        Op::Ne { dst, a, b } => rr(Tag::Ne, dst, a, b, 0, 0, 0),
        Op::And { dst, a, b } => rr(Tag::And, dst, a, b, 0, 0, 0),
        Op::Or { dst, a, b } => rr(Tag::Or, dst, a, b, 0, 0, 0),
        Op::Not { dst, src } => rr(Tag::Not, dst, src, 0, 0, 0, 0),
        Op::Select { dst, cond, t, f } => rr(Tag::Select, dst, cond, t, f, 0, 0),
        Op::MaskedMov { dst, src } => rr(Tag::MaskedMov, dst, src, 0, 0, 0, 0),
        Op::MaskedAdd { dst, a, b } => rr(Tag::MaskedAdd, dst, a, b, 0, 0, 0),
        Op::MaskedSub { dst, a, b } => rr(Tag::MaskedSub, dst, a, b, 0, 0, 0),
        Op::MaskedMul { dst, a, b } => rr(Tag::MaskedMul, dst, a, b, 0, 0, 0),
        Op::MaskedMulAdd { dst, a, b, c } => rr(Tag::MaskedMulAdd, dst, a, b, c, 0, 0),
        Op::MaskedClearIf { dst, cond } => rr(Tag::MaskedClearIf, dst, cond, 0, 0, 0, 0),
        Op::Jump { target } => Some(FastOp::new(Tag::Jump, 0, 0, 0, 0, 0, tgt(target)?)),
        Op::LoopPush { cond, exit } => Some(FastOp::new(
            Tag::LoopPush,
            reg(cond)?,
            0,
            0,
            0,
            0,
            tgt(exit)?,
        )),
        Op::LoopLt { a, b, exit } => Some(FastOp::new(
            Tag::LoopLt,
            reg(a)?,
            reg(b)?,
            0,
            0,
            0,
            tgt(exit)?,
        )),
        Op::LoopLtAnd { a, b, flag, exit } => Some(FastOp::new(
            Tag::LoopLtAnd,
            reg(a)?,
            reg(b)?,
            reg(flag)?,
            0,
            0,
            tgt(exit)?,
        )),
        Op::LoopEnd { target } => Some(FastOp::new(Tag::LoopEnd, 0, 0, 0, 0, 0, tgt(target)?)),
        Op::MaskPush { cond, skip } => Some(FastOp::new(
            Tag::MaskPush,
            reg(cond)?,
            0,
            0,
            0,
            0,
            tgt(skip)?,
        )),
        Op::IfCmp { op, a, b, skip } => Some(FastOp::new(
            Tag::IfCmp,
            reg(a)?,
            reg(b)?,
            op as u8,
            0,
            0,
            tgt(skip)?,
        )),
        Op::MaskElse { skip } => Some(FastOp::new(Tag::MaskElse, 0, 0, 0, 0, 0, tgt(skip)?)),
        Op::MaskPop => Some(FastOp::new(Tag::MaskPop, 0, 0, 0, 0, 0, 0)),
        Op::ExitIf { cond, flag, skip } => Some(FastOp::new(
            Tag::ExitIf,
            reg(cond)?,
            reg(flag)?,
            0,
            0,
            0,
            tgt(skip)?,
        )),
        Op::ExitIfCmp {
            op,
            a,
            b,
            flag,
            skip,
        } => Some(FastOp::new(
            Tag::ExitIfCmp,
            reg(a)?,
            reg(b)?,
            reg(flag)?,
            op as u8,
            0,
            tgt(skip)?,
        )),
        Op::EndIfExit { flag, skip } => Some(FastOp::new(
            Tag::EndIfExit,
            reg(flag)?,
            0,
            0,
            0,
            0,
            tgt(skip)?,
        )),
        Op::ReturnVec4 { src } => Some(FastOp::new(Tag::ReturnVec4, reg(src)?, 0, 0, 0, 0, 0)),
        Op::Discard => Some(FastOp::new(Tag::Discard, 0, 0, 0, 0, 0, 0)),
        // `len` counts the packed ops that follow, so the marker itself is self-contained.
        Op::UniformSpan { len } => Some(FastOp::new(Tag::UniformSpan, 0, 0, 0, 0, 0, len)),
        // Every cold op shares one out-of-line handler keyed by its `Op` index.
        _ => Some(FastOp::new(Tag::Slow, 0, 0, 0, 0, 0, idx)),
    }
}

/// Replaces the immediate field of `op`, preserving tag and operand bytes.
#[inline(always)]
fn with_imm(op: FastOp, imm: u16) -> FastOp {
    FastOp((op.0 & 0x0000_FFFF_FFFF_FFFF) | ((imm as u64) << 48))
}

/// True for tags whose immediate field is an op index that moves when ops are fused.
#[inline(always)]
fn jump_target_tag(tag: u8) -> bool {
    matches!(
        tag,
        Tag::Jump
            | Tag::LoopPush
            | Tag::LoopLt
            | Tag::LoopLtAnd
            | Tag::LoopEnd
            | Tag::MaskPush
            | Tag::IfCmp
            | Tag::MaskElse
            | Tag::ExitIf
            | Tag::ExitIfCmp
            | Tag::EndIfExit
            | Tag::IfCmpMov
            | Tag::MaskElseAdd
            | Tag::EndIfExitMul
            | Tag::MaskPopIfCmp
            | Tag::MaskPopMaskedAddLoopEnd
            | Tag::MaskedAddMaskPopMaskedAddLoopEnd
            | Tag::MulMulAddExitVecBin2
            | Tag::SubMulMaskedAddChain
            | Tag::MaskElseAddPop
            | Tag::MaskPushMov
            | Tag::MaskPushMov2
    )
}

/// Fuses one adjacent op pair into a single packed op; operands stay single bytes, with the last
/// two packed into the immediate for seven-operand pairs. `next` is the tag after the pair, so a
/// rule that would preempt a longer chain can stand aside for it.
#[inline(always)]
fn fuse_pair(a: FastOp, b: FastOp, next: u8) -> Option<FastOp> {
    let pair_imm = |lo: u8, hi: u8| u16::from(lo) | (u16::from(hi) << 8);
    match (a.tag(), b.tag()) {
        (Tag::Mul, Tag::Fract) if b.b() == a.a() => {
            Some(FastOp::new(Tag::MulFract, a.a(), a.b(), a.c(), b.a(), 0, 0))
        }
        (Tag::Sub, Tag::MulAdd)
            if b.b() == a.a() && b.d() == a.c() && a.a() != a.c() && b.c() != a.a() =>
        {
            Some(FastOp::new(
                Tag::SubMulAddFast,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.c(),
                0,
            ))
        }
        (Tag::Sub, Tag::MulAdd) => Some(FastOp::new(
            Tag::SubMulAdd,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            pair_imm(b.c(), b.d()),
        )),
        (Tag::MulAdd, Tag::UnaryMath) => Some(FastOp::new(
            Tag::MulAddUnary,
            a.a(),
            a.b(),
            a.c(),
            a.d(),
            b.a(),
            pair_imm(b.b(), b.c()),
        )),
        (Tag::Sub, Tag::Mul) => Some(FastOp::new(
            Tag::SubMul,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            pair_imm(b.c(), 0),
        )),
        (Tag::Mul, Tag::MaskedMulAdd) => Some(FastOp::new(
            Tag::MulMaskedMulAdd,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            pair_imm(b.c(), b.d()),
        )),
        (Tag::MaskedAdd, Tag::MaskedMulAdd) => Some(FastOp::new(
            Tag::MaskedAddMaskedMulAdd,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            pair_imm(b.c(), b.d()),
        )),
        (Tag::ArgDot3, Tag::VecFmsubS)
            if a.d() == 4
                && a.imm() == SELF_SEED_SCORE
                && a.e() & 0x7F == CmpOp::Gt as u8
                && a.e() & 0x80 != 0
                && b.e() == 3 =>
        {
            Some(FastOp::new(
                Tag::ArgDot3VecFmsub,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.b(),
                pair_imm(b.c(), b.d()),
            ))
        }
        (Tag::ArgDot3VecFmsub, Tag::ArgDot3VecFmsub)
            if a.e() == a.b()
                && (a.imm() >> 8) as u8 == a.a()
                && dot3_disjoint(a.d(), a.b(), a.a(), 3, 3)
                && b.e() == b.b()
                && (b.imm() >> 8) as u8 == b.a()
                && dot3_disjoint(b.d(), b.b(), b.a(), 3, 3)
                && b.b() == a.d()
                && b.c() == a.c()
                && b.imm() as u8 == a.imm() as u8 =>
        {
            Some(FastOp::new(
                Tag::ArgDot3VecFmsub2,
                a.a(),
                b.a(),
                a.b(),
                a.c(),
                a.d(),
                u16::from(b.d()) | (u16::from(a.imm() as u8) << 8),
            ))
        }
        (Tag::IfCmp, Tag::MaskedMov) => Some(FastOp::new(
            Tag::IfCmpMov,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            a.imm(),
        )),
        (Tag::MaskElse, Tag::MaskedAdd) => Some(FastOp::new(
            Tag::MaskElseAdd,
            b.a(),
            b.b(),
            b.c(),
            0,
            0,
            a.imm(),
        )),
        (Tag::Mul, Tag::Max) => Some(FastOp::new(
            Tag::MulMax,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            u16::from(b.c()),
        )),
        (Tag::EndIfExit, Tag::Mul) => Some(FastOp::new(
            Tag::EndIfExitMul,
            a.a(),
            b.a(),
            b.b(),
            b.c(),
            0,
            a.imm(),
        )),
        (Tag::Gt, Tag::Gt) => Some(FastOp::new(
            Tag::GtGt,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            u16::from(b.c()),
        )),
        (Tag::Or, Tag::MaskedClearIf) => Some(FastOp::new(
            Tag::OrMaskedClearIf,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            0,
        )),
        (Tag::MaskPop, Tag::MaskedAdd) => Some(FastOp::new(
            Tag::MaskPopMaskedAdd,
            b.a(),
            b.b(),
            b.c(),
            0,
            0,
            0,
        )),
        (Tag::MaskPop, Tag::IfCmp) => Some(FastOp::new(
            Tag::MaskPopIfCmp,
            b.a(),
            b.b(),
            b.c(),
            0,
            0,
            b.imm(),
        )),
        (Tag::MaskPopMaskedAdd, Tag::LoopEnd) => Some(FastOp::new(
            Tag::MaskPopMaskedAddLoopEnd,
            a.a(),
            a.b(),
            a.c(),
            0,
            0,
            b.imm(),
        )),
        (Tag::MaskedAdd, Tag::MaskPopMaskedAddLoopEnd)
            if a.b() == a.a() && b.b() == b.a() && a.c() == b.c() && a.c() != a.a() =>
        {
            Some(FastOp::new(
                Tag::MaskedAddMaskPopMaskedAddLoopEnd,
                a.a(),
                b.a(),
                a.c(),
                0,
                0,
                b.imm(),
            ))
        }
        (Tag::Add, Tag::Mul) => {
            let fast = if b.b() == a.a() { 0x8000 } else { 0 };
            Some(FastOp::new(
                Tag::AddMul,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.b(),
                u16::from(b.c()) | fast,
            ))
        }
        (Tag::MulAddUnary, Tag::MulFract)
            if a.imm() as u8 == a.a() && b.a() == a.a() && b.b() == a.e() && b.d() == a.e() =>
        {
            // Bit 7 of the high immediate byte marks a hash step whose intermediate writes
            // cannot alias `b.c()`, so the hot arm runs it without per-op alias checks.
            let safe = b.c() != a.a() && b.c() != a.e() && a.e() != a.a();
            let code = (a.imm() >> 8) as u8 | if safe { 0x80 } else { 0 };
            Some(FastOp::new(
                Tag::MulAddUnaryMulFract,
                a.a(),
                a.b(),
                a.c(),
                a.d(),
                a.e(),
                pair_imm(b.c(), code),
            ))
        }
        // Two masked moves stay independent only when they write different slots: the fused body
        // reads both old values before either store, so a shared destination would see the first
        // store instead of the pre-pair value the second move reads. The first destination must
        // also not be the second source, which the unfused pair would read after the first store.
        (Tag::MaskedMov, Tag::MaskedMov) if a.a() != b.a() && a.a() != b.b() => Some(FastOp::new(
            Tag::MaskedMov2,
            a.a(),
            a.b(),
            b.a(),
            b.b(),
            0,
            0,
        )),
        // A `MulAdd` feeding a unary op already chains into `MulAddUnary` + `MulFract`, which is
        // shorter than taking the `Mul` here and leaving the unary pair split.
        (Tag::Mul, Tag::MulAdd) if b.d() == a.a() && next != Tag::UnaryMath => Some(FastOp::new(
            Tag::MulMulAdd,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            u16::from(b.c()),
        )),
        // `Max`/`Min` read their result in either operand slot, so the flag in the immediate says
        // which side the subtraction lands on and the fused body keeps the operand order.
        (Tag::Sub, Tag::Max) if b.b() == a.a() => Some(FastOp::new(
            Tag::SubMax,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.c(),
            0,
        )),
        (Tag::Sub, Tag::Max) if b.c() == a.a() => Some(FastOp::new(
            Tag::SubMax,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            1,
        )),
        (Tag::Sub, Tag::Min) if b.b() == a.a() => Some(FastOp::new(
            Tag::SubMin,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.c(),
            0,
        )),
        (Tag::Sub, Tag::Min) if b.c() == a.a() => Some(FastOp::new(
            Tag::SubMin,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            1,
        )),
        // Two unrelated multiplies: the fused body loads both operand pairs before the first
        // store, so the first destination must not be an operand of the second.
        (Tag::Mul, Tag::Mul) if a.a() != b.b() && a.a() != b.c() => Some(FastOp::new(
            Tag::Mul2,
            a.a(),
            a.b(),
            a.c(),
            b.b(),
            b.c(),
            u16::from(b.a()),
        )),
        (Tag::MulAdd, Tag::MulAdd) if b.d() == a.a() => Some(FastOp::new(
            Tag::MulAddMulAdd,
            a.a(),
            a.b(),
            a.c(),
            a.d(),
            b.a(),
            pair_imm(b.b(), b.c()),
        )),
        (Tag::MaskPush, Tag::MaskedMov) => Some(FastOp::new(
            Tag::MaskPushMov,
            a.a(),
            b.a(),
            b.b(),
            0,
            0,
            a.imm(),
        )),
        (Tag::MaskPush, Tag::MaskedMov2) => Some(FastOp::new(
            Tag::MaskPushMov2,
            a.a(),
            b.a(),
            b.b(),
            b.c(),
            b.d(),
            a.imm(),
        )),
        (Tag::Div, Tag::Lt) => Some(FastOp::new(
            Tag::DivLt,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            u16::from(b.c()),
        )),
        (Tag::Max, Tag::Min) => Some(FastOp::new(
            Tag::MaxMin,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.b(),
            u16::from(b.c()),
        )),
        // `sqrt(b*b + c*c)` with the multiply-add destination read by the root and the multiply
        // destination overwritten by it: the product stays local instead of round-tripping.
        (Tag::MulMulAdd, Tag::Sqrt)
            if b.a() == a.a() && b.b() == a.d() && a.a() != a.e() && a.a() != a.imm() as u8 =>
        {
            Some(FastOp::new(
                Tag::SqrtMulMulAdd,
                a.a(),
                a.b(),
                a.c(),
                a.d(),
                a.e(),
                a.imm(),
            ))
        }
        // `max(fwidth(x), eps)`: bit 0 of the immediate marks a fused max whose destination and
        // other operand ride in `d` and `e`; the derivative stays in a register for the max.
        (Tag::Deriv, Tag::Max) if a.imm() == 0 && a.c() == 2 && b.b() == a.a() => Some(
            FastOp::new(Tag::Deriv, a.a(), a.b(), a.c(), b.a(), b.c(), 1),
        ),
        (Tag::VecLoadInput, Tag::ReturnVec4)
            if a.b() == 4 && b.a() == a.a() && a.imm() <= u8::MAX as u16 =>
        {
            Some(FastOp::new(
                Tag::VecLoadInputReturnVec4,
                a.a(),
                a.imm() as u8,
                0,
                0,
                0,
                0,
            ))
        }
        (Tag::LoadInput, Tag::StoreOutput) if b.a() == a.a() && b.imm() <= u8::MAX as u16 => {
            Some(FastOp::new(
                Tag::LoadInputStoreOutput,
                a.a(),
                b.imm() as u8,
                0,
                0,
                0,
                a.imm(),
            ))
        }
        (Tag::VecBinS, Tag::VecBinS)
            if a.e() == VecBinOp::Mul as u8
                && b.e() == VecBinOp::Add as u8
                && b.b() == a.a()
                && b.d() == a.d()
                && a.d() <= 4
                && ranges_disjoint_or_same(a.a(), a.b(), a.d())
                && ranges_disjoint_or_same(b.a(), b.b(), b.d())
                && ranges_disjoint_or_same(b.a(), a.b(), a.d())
                && !reg_in_window(b.c(), a.a(), a.d()) =>
        {
            let skip_dst1 = if a.a() == b.a() { 0x100 } else { 0 };
            Some(FastOp::new(
                Tag::VecBinSMulAddS,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.c(),
                u16::from(a.d()) | skip_dst1,
            ))
        }
        (Tag::VecBinS, Tag::VecBinS)
            if a.e() == VecBinOp::Mul as u8
                && (b.e() == VecBinOp::Sub as u8 || b.e() == VecBinOp::SubR as u8)
                && b.b() == a.a()
                && b.d() == a.d()
                && a.d() <= 4
                && ranges_disjoint_or_same(a.a(), a.b(), a.d())
                && ranges_disjoint_or_same(b.a(), b.b(), b.d())
                && ranges_disjoint_or_same(b.a(), a.b(), a.d())
                && !reg_in_window(b.c(), a.a(), a.d()) =>
        {
            let rev = if b.e() == VecBinOp::SubR as u8 {
                0x100
            } else {
                0
            };
            Some(FastOp::new(
                Tag::VecBinSMulSub,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.c(),
                u16::from(a.d()) | rev,
            ))
        }
        (Tag::VecBinS, Tag::VecBinS)
            if a.e() == VecBinOp::Mul as u8
                && b.e() == VecBinOp::Mul as u8
                && b.b() == a.a()
                && b.d() == a.d()
                && a.d() <= 4
                && ranges_disjoint_or_same(a.a(), a.b(), a.d())
                && ranges_disjoint_or_same(b.a(), b.b(), b.d())
                && ranges_disjoint_or_same(b.a(), a.b(), a.d())
                && !reg_in_window(b.c(), a.a(), a.d()) =>
        {
            Some(FastOp::new(
                Tag::VecBinSMulMul,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.c(),
                u16::from(a.d()),
            ))
        }
        // Three-lane vector add/sub followed by the normalization of its result: the difference
        // stays in locals instead of round-tripping through the register file.
        (Tag::VecBin, Tag::Norm3)
            if a.d() == 3
                && b.b() == a.a()
                && (a.e() == VecBinOp::Add as u8 || a.e() == VecBinOp::Sub as u8)
                && ranges_disjoint_or_same(a.a(), a.b(), 3)
                && ranges_disjoint_or_same(a.a(), a.c(), 3) =>
        {
            Some(FastOp::new(
                Tag::VecBinNorm3,
                b.a(),
                a.a(),
                a.b(),
                a.c(),
                a.e(),
                0,
            ))
        }
        // `dot3(a, b)` followed by a `Max` that reads the dot: the dot stays in a register for
        // the clamp while its destination is still written for later readers.
        (Tag::Dot3, Tag::Max) if b.b() == a.a() => Some(FastOp::new(
            Tag::Dot3Max,
            b.a(),
            a.a(),
            a.b(),
            a.c(),
            b.c(),
            1,
        )),
        (Tag::Dot3, Tag::Max) if b.c() == a.a() => Some(FastOp::new(
            Tag::Dot3Max,
            b.a(),
            a.a(),
            a.b(),
            a.c(),
            b.b(),
            0,
        )),
        _ => None,
    }
}

/// True when two equal-length register windows `a..a + count` and `b..b + count` never overlap.
#[inline(always)]
fn ranges_disjoint(a: u8, b: u8, count: u8) -> bool {
    let (a, b, n) = (u16::from(a), u16::from(b), u16::from(count));
    a + n <= b || b + n <= a
}

/// True when two equal-length windows are either disjoint or start at the same register, where a
/// lane reads a slot before writing the same slot.
#[inline(always)]
fn ranges_disjoint_or_same(a: u8, b: u8, count: u8) -> bool {
    a == b || ranges_disjoint(a, b, count)
}

/// True when register `r` lies inside the `count`-slot window starting at `base`.
#[inline(always)]
fn reg_in_window(r: u8, base: u8, count: u8) -> bool {
    let (r, base, end) = (
        u16::from(r),
        u16::from(base),
        u16::from(base) + u16::from(count),
    );
    r >= base && r < end
}

/// Fuses `VecFmaddS`, `VecUn Floor` and `VecUn Fract` on the same destination into one packed op.
/// Both unary ops must read the fmadd result and share its lane count. A `MaskPush` guarding two
/// independent masked moves also folds into one op so the push and both moves stay a single
/// dispatch.
#[inline(always)]
fn fuse_triple(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() == Tag::MaskPush && b.tag() == Tag::MaskedMov && c.tag() == Tag::MaskedMov {
        if b.a() != c.a() && b.a() != c.b() {
            return Some(FastOp::new(
                Tag::MaskPushMov2,
                a.a(),
                b.a(),
                b.b(),
                c.a(),
                c.b(),
                a.imm(),
            ));
        }
        return None;
    }
    // `z.xy * z.xy` feeding a dot product, an early-exit compare on that dot and a second
    // `z.xy * z.xy`: the second multiply reuses the first square and the source of the dot.
    if a.tag() == Tag::MulMulAdd && b.tag() == Tag::ExitIfCmp && c.tag() == Tag::VecBin {
        let sd = u16::from(a.a());
        let ss = u16::from(a.b());
        let disjoint = sd + 1 < ss || ss + 1 < sd;
        if a.c() == a.b()
            && a.imm() <= u16::from(u8::MAX)
            && a.e() == a.imm() as u8
            && a.d() == a.a().wrapping_add(1)
            && a.e() == a.b().wrapping_add(1)
            && b.ra() == a.rd()
            && c.e() == VecBinOp::Mul as u8
            && c.rd() == 2
            && c.rb() == c.rc()
            && c.ra() == a.ra()
            && c.rb() == a.rb()
            && disjoint
            && b.c() != a.b()
            && b.c() != a.b().wrapping_add(1)
            && b.c() != a.a()
            && u16::from(b.b()) != a.rd()
            && u16::from(b.c()) != a.rd()
        {
            return Some(FastOp::new(
                Tag::MulMulAddExitVecBin2,
                a.a(),
                a.b(),
                b.b(),
                b.c(),
                b.d(),
                b.imm(),
            ));
        }
    }
    if a.tag() == Tag::Sub && b.tag() == Tag::Div && c.tag() == Tag::Clamp {
        if b.b() == a.a()
            && c.b() == b.a()
            && c.a() == a.a()
            && b.a() != a.a()
            && b.c() != a.a()
            && c.c() != a.a()
            && c.d() != a.a()
            && c.c() != b.a()
            && c.d() != b.a()
        {
            return Some(FastOp::new(
                Tag::SubDivClamp,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                b.c(),
                u16::from(c.c()) | (u16::from(c.d()) << 8),
            ));
        }
        return None;
    }
    if a.tag() != Tag::VecFmaddS
        || b.tag() != Tag::VecUn
        || c.tag() != Tag::VecUn
        || b.e() != VecUnOp::Floor as u8
        || c.e() != VecUnOp::Fract as u8
        || b.b() != a.a()
        || c.b() != a.a()
        || b.d() != a.e()
        || c.d() != a.e()
    {
        return None;
    }
    let count = a.e();
    let safe = ranges_disjoint(b.a(), a.a(), count)
        && ranges_disjoint_or_same(c.a(), a.a(), count)
        && ranges_disjoint_or_same(b.a(), c.a(), count)
        && ranges_disjoint_or_same(b.a(), a.b(), count)
        && ranges_disjoint_or_same(b.a(), a.d(), count)
        && ranges_disjoint_or_same(c.a(), a.b(), count)
        && ranges_disjoint_or_same(c.a(), a.d(), count);
    // Bit 15 marks interleave-safe register windows so the hot arm runs one lane at a time.
    let imm = u16::from(c.a()) | (u16::from(count) << 8) | if safe { 0x8000 } else { 0 };
    Some(FastOp::new(
        Tag::VecFmaddFloorFract,
        a.a(),
        a.b(),
        a.c(),
        a.d(),
        b.a(),
        imm,
    ))
}

/// Fuses the Mandelbrot inner-loop chain `dot`/`exit`, `SubMul` and `MaskedAddMaskedMulAdd`
/// into one super-op whose two following words carry the original second and third ops.
fn fuse_sub_mul_masked_add_chain(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::MulMulAddExitVecBin2
        || b.tag() != Tag::SubMul
        || c.tag() != Tag::MaskedAddMaskedMulAdd
    {
        return None;
    }
    let (ra7, rb7, rc7, rd7) = (a.a(), a.b(), a.c(), a.d());
    let rb7n = rb7.wrapping_add(1);
    let ra7n = ra7.wrapping_add(1);
    let (ra8, rb8, rc8, rd8, re8) = (b.a(), b.b(), b.c(), b.d(), b.e());
    let bimm8 = b.imm() as u8;
    let (ma_dst, ma_a, mm_a, mm_dst) = (c.a(), c.b(), c.e(), c.d());
    let op3_c = c.c();
    let lo = c.imm() as u8;
    let hi = (c.imm() >> 8) as u8;
    // The handler reuses the squared component, its sibling and the cached `sq`/`ds` values
    // across the mask update, so the fusion requires the strict Mandelbrot register layout
    // where none of the intermediate stores aliases them.
    let dests = [ra7n, ra8, rd8, ma_dst, mm_dst];
    let source_clashes_dest = |r: u8| dests.iter().any(|&d| d == r);
    if rb8 != ra7
        || rc8 != ra7n
        || rd8 != ra7
        || rd7 == ra7
        || rd7 == rb7n
        || rd7 == rb7
        || ra7 == rb7n
        || ra7 == rb7
        || ra7n == rb7
        || ra7n == rb7n
        || ra7 == rc7
        || re8 == ra7
        || bimm8 == ra7
        || bimm8 != rb7
        || ma_a != ra8
        || mm_a != rd8
        || ma_dst == rd8
        || ma_dst != rb7
        || mm_dst != rb7n
        || lo != rb7n
        || ra8 == rb7
        || ra8 == rb7n
        || source_clashes_dest(re8)
        || source_clashes_dest(op3_c)
        || source_clashes_dest(hi)
    {
        return None;
    }
    Some(FastOp::new(
        Tag::SubMulMaskedAddChain,
        a.a(),
        a.b(),
        a.c(),
        a.d(),
        a.e(),
        a.imm(),
    ))
}

/// Fuses the three-step bilinear mix `SubMulAddFast` sequence into one chain whose next two words
/// carry the original second and third ops, keeping the intermediate differences and mixes in
/// registers instead of round-tripping through the register file.
fn fuse_sub_mul_add_chain(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::SubMulAddFast
        || b.tag() != Tag::SubMulAddFast
        || c.tag() != Tag::SubMulAddFast
    {
        return None;
    }
    let (a0, d0) = (a.a(), a.d());
    let (b1, c1, e1) = (b.b(), b.c(), b.e());
    if b1 == a0 || b1 == d0 || c1 == a0 || c1 == d0 || e1 == a0 || e1 == d0 {
        return None;
    }
    Some(FastOp::new(
        Tag::SubMulAddChain,
        a.a(),
        a.b(),
        a.c(),
        a.d(),
        a.e(),
        0,
    ))
}

/// Fuses `VecBin Mul` (square), `VecBinSMulSub` (`s2 - f*s1` or `f*s1 - s2`) and `VecBin Mul` of
/// the square by the subtract result into one chain whose next two words carry the original tail
/// ops, keeping the square and subtract result in registers.
fn fuse_vec_bin_smooth_u(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::VecBin || b.tag() != Tag::VecBinSMulSub || c.tag() != Tag::VecBin {
        return None;
    }
    let mul = VecBinOp::Mul as u8;
    if a.e() != mul || c.e() != mul {
        return None;
    }
    let count = a.d();
    if count == 0 || count > 4 {
        return None;
    }
    if b.imm() & 0xFF != u16::from(count) || c.d() != count {
        return None;
    }
    let src = a.b();
    if a.c() != src || b.b() != src {
        return None;
    }
    let (f2, t, v, u) = (a.a(), b.a(), b.d(), c.a());
    if !ranges_disjoint(f2, src, count)
        || !ranges_disjoint(f2, t, count)
        || !ranges_disjoint(f2, v, count)
    {
        return None;
    }
    if !ranges_disjoint_or_same(src, t, count)
        || !ranges_disjoint_or_same(src, v, count)
        || !ranges_disjoint_or_same(t, v, count)
    {
        return None;
    }
    if !ranges_disjoint_or_same(u, f2, count)
        || !ranges_disjoint_or_same(u, t, count)
        || !ranges_disjoint_or_same(u, v, count)
        || !ranges_disjoint_or_same(u, src, count)
    {
        return None;
    }
    if reg_in_window(b.c(), f2, count) || reg_in_window(b.e(), f2, count) {
        return None;
    }
    if c.b() != f2 || c.c() != v {
        return None;
    }
    Some(FastOp::new(
        Tag::VecBinSmoothU,
        a.a(),
        a.b(),
        a.c(),
        a.d(),
        a.e(),
        0,
    ))
}

/// Fuses three scalar `Mul`s where the second multiplies the first result and the third squares
/// the second, keeping the intermediate products in registers.
fn fuse_mul_chain3(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::Mul || b.tag() != Tag::Mul || c.tag() != Tag::Mul {
        return None;
    }
    let a1 = a.a();
    let a2 = b.a();
    if b.b() != a1 && b.c() != a1 {
        return None;
    }
    if c.b() != a2 || c.c() != a2 {
        return None;
    }
    Some(FastOp::new(Tag::MulChain3, a.a(), a.b(), a.c(), 0, 0, 0))
}

/// Fuses a two-lane vector subtract plus the third scalar subtract and the `Norm3` of the
/// resulting vec3 into one super-op whose two following words carry the original tail ops.
fn fuse_vec3_sub_norm3(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if b.tag() != Tag::Sub || c.tag() != Tag::Norm3 {
        return None;
    }
    let b2 = a.a().wrapping_add(2);
    let is_s = match a.tag() {
        Tag::VecBin => {
            if a.e() != VecBinOp::Sub as u8
                || !ranges_disjoint_or_same(a.a(), a.c(), 2)
                || reg_in_window(b2, a.c(), 2)
            {
                return None;
            }
            false
        }
        Tag::VecBinS => {
            if a.e() != VecBinOp::SubR as u8 || a.c() == b2 {
                return None;
            }
            true
        }
        _ => return None,
    };
    if a.d() != 2
        || !ranges_disjoint_or_same(a.a(), a.b(), 2)
        || reg_in_window(b2, a.b(), 2)
        || b.a() != b2
        || c.b() != a.a()
        || reg_in_window(b.b(), a.a(), 3)
        || reg_in_window(b.c(), a.a(), 3)
    {
        return None;
    }
    let imm = u16::from(b.c()) | if is_s { 0x100 } else { 0 };
    Some(FastOp::new(
        Tag::Vec3SubNorm3,
        c.a(),
        a.a(),
        a.b(),
        a.c(),
        b.b(),
        imm,
    ))
}

/// Fuses `VecLoadInput`, a following `LoadInputStoreOutput` of another register, and
/// `ReturnVec4` of the loaded window into one super-op.
fn fuse_vec_load_return(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::VecLoadInput
        || b.tag() != Tag::LoadInputStoreOutput
        || c.tag() != Tag::ReturnVec4
    {
        return None;
    }
    if a.b() != 4
        || c.a() != a.a()
        || a.imm() > u8::MAX as u16
        || b.imm() > u8::MAX as u16
        || reg_in_window(b.a(), a.a(), 4)
    {
        return None;
    }
    Some(FastOp::new(
        Tag::VecLoadInputReturnVec4,
        a.a(),
        a.imm() as u8,
        b.a(),
        b.b(),
        b.imm() as u8,
        1,
    ))
}

/// Fuses a scalar `Mul`, `Add` or fast `AddMul` with the following safe-range
/// `MulAddUnaryMulFract` sine step, forwarding the scalar result into the sine's multiply-add.
/// The head records the scalar shape in `e` (1 = `Mul`, 2 = `Add`, 3 = fast `AddMul`) and keeps
/// the original second op word after it.
fn fuse_scalar_sin_chain(a: FastOp, b: FastOp) -> Option<FastOp> {
    if b.tag() != Tag::MulAddUnaryMulFract || (b.imm() >> 8) != 0x80 {
        return None;
    }
    let (a2, e2) = (b.a(), b.e());
    if a2 == e2 {
        return None;
    }
    match a.tag() {
        Tag::Mul | Tag::Add => {
            let kind = if a.tag() == Tag::Mul { 1 } else { 2 };
            let write_reg = a.a();
            if a.b() == a.c()
                || a.b() == write_reg
                || a.c() == write_reg
                || write_reg == a2
                || write_reg == e2
            {
                return None;
            }
            Some(FastOp::new(
                Tag::ScalarSinChain,
                a.a(),
                a.b(),
                a.c(),
                0,
                kind,
                0,
            ))
        }
        Tag::AddMul if a.imm() & 0x8000 != 0 => {
            let (a1, d1) = (a.a(), a.d());
            if d1 == a1 || b.a() != a1 || d1 == a2 || d1 == e2 {
                return None;
            }
            let bimm = a.imm() as u8;
            if a.b() == a.c() || a.b() == d1 || a.c() == d1 || bimm == d1 || bimm == a1 {
                return None;
            }
            let (bb, bc, bd, bk) = (b.b(), b.c(), b.d(), b.imm() as u8);
            if bb == a1 || bc == a1 || bd == a1 || bk == a1 {
                return None;
            }
            Some(FastOp::new(
                Tag::ScalarSinChain,
                a.a(),
                a.b(),
                a.c(),
                a.d(),
                3,
                a.imm(),
            ))
        }
        _ => None,
    }
}

/// Applies the adjacent-op peepholes until no rule fires, remapping jump targets and keeping
/// uniform spans intact.
fn fuse_ops(raw: &[FastOp]) -> Option<Vec<FastOp>> {
    let mut cur = fuse_pass(raw)?;
    for _ in 0..3 {
        let next = fuse_pass(&cur)?;
        if next.len() == cur.len() {
            return Some(next);
        }
        cur = next;
    }
    Some(cur)
}

/// One peephole sweep over the adjacent-op pairs and triples.
fn fuse_pass(raw: &[FastOp]) -> Option<Vec<FastOp>> {
    let n = raw.len();
    let mut frozen = vec![false; n];
    let mut pc = 0usize;
    while pc < n {
        if raw[pc].tag() == Tag::UniformSpan {
            let end = pc + 1 + usize::from(raw[pc].imm());
            if end > n {
                return None;
            }
            for slot in &mut frozen[pc..end] {
                *slot = true;
            }
            pc = end;
        } else {
            pc += 1;
        }
    }
    let mut targets = vec![false; n + 1];
    let mut target_hits = vec![0u16; n + 1];
    for op in raw {
        if jump_target_tag(op.tag()) {
            let t = usize::from(op.imm());
            if t > n {
                return None;
            }
            targets[t] = true;
            target_hits[t] = target_hits[t].saturating_add(1);
        }
    }
    let mut out = Vec::with_capacity(n);
    let mut map = vec![0u16; n + 1];
    let mut i = 0usize;
    while i < n {
        match raw[i].tag() {
            Tag::SubMulMaskedAddChain => {
                if i + 2 >= n || out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(raw[i + k]);
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            Tag::SubMulAddChain | Tag::VecBinSmoothU | Tag::MulChain3 | Tag::Vec3SubNorm3 => {
                if i + 2 >= n || out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(raw[i + k]);
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            Tag::ScalarSinChain => {
                if i + 1 >= n || out.len() + 1 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                out.push(raw[i]);
                out.push(raw[i + 1]);
                map[i] = at;
                map[i + 1] = at + 1;
                i += 2;
                continue;
            }
            _ => {}
        }
        // `MaskElse` skips to the following `MaskPop` when no lane is active, so folding the
        // pop into the op still runs it on both paths; the skip target becomes the op after.
        if i + 1 < n
            && !frozen[i]
            && !frozen[i + 1]
            && raw[i].tag() == Tag::MaskElseAdd
            && raw[i + 1].tag() == Tag::MaskPop
            && usize::from(raw[i].imm()) == i + 1
            && target_hits[i + 1] == 1
        {
            let at = u16::try_from(out.len()).ok()?;
            let next = u16::try_from(i + 2).ok()?;
            out.push(FastOp::new(
                Tag::MaskElseAddPop,
                raw[i].a(),
                raw[i].b(),
                raw[i].c(),
                0,
                0,
                next,
            ));
            map[i] = at;
            map[i + 1] = at;
            i += 2;
            continue;
        }
        if i + 2 < n
            && !frozen[i]
            && !frozen[i + 1]
            && !frozen[i + 2]
            && !targets[i + 1]
            && !targets[i + 2]
        {
            if let Some(fused) = fuse_triple(raw[i], raw[i + 1], raw[i + 2]) {
                let at = u16::try_from(out.len()).ok()?;
                out.push(fused);
                map[i] = at;
                map[i + 1] = at;
                map[i + 2] = at;
                i += 3;
                continue;
            }
            if let Some(head) = fuse_sub_mul_masked_add_chain(raw[i], raw[i + 1], raw[i + 2]) {
                if out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(if k == 0 { head } else { raw[i + k] });
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            if let Some(head) = fuse_sub_mul_add_chain(raw[i], raw[i + 1], raw[i + 2]) {
                if out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(if k == 0 { head } else { raw[i + k] });
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            if let Some(head) = fuse_vec_bin_smooth_u(raw[i], raw[i + 1], raw[i + 2]) {
                if out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(if k == 0 { head } else { raw[i + k] });
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            if let Some(head) = fuse_mul_chain3(raw[i], raw[i + 1], raw[i + 2]) {
                if out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(if k == 0 { head } else { raw[i + k] });
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            if let Some(head) = fuse_vec3_sub_norm3(raw[i], raw[i + 1], raw[i + 2]) {
                if out.len() + 2 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                for k in 0..3 {
                    out.push(if k == 0 { head } else { raw[i + k] });
                    map[i + k] = at + k as u16;
                }
                i += 3;
                continue;
            }
            if let Some(fused) = fuse_vec_load_return(raw[i], raw[i + 1], raw[i + 2]) {
                let at = u16::try_from(out.len()).ok()?;
                out.push(fused);
                map[i] = at;
                map[i + 1] = at;
                map[i + 2] = at;
                i += 3;
                continue;
            }
        }
        let else_heads_target = raw[i].tag() != Tag::MaskElse || targets[i];
        if else_heads_target && i + 1 < n && !frozen[i] && !frozen[i + 1] && !targets[i + 1] {
            if let Some(head) = fuse_scalar_sin_chain(raw[i], raw[i + 1]) {
                if out.len() + 1 > u16::MAX as usize {
                    return None;
                }
                let at = u16::try_from(out.len()).ok()?;
                out.push(head);
                out.push(raw[i + 1]);
                map[i] = at;
                map[i + 1] = at + 1;
                i += 2;
                continue;
            }
            let next = if i + 2 < n {
                raw[i + 2].tag()
            } else {
                Tag::Slow
            };
            if let Some(fused) = fuse_pair(raw[i], raw[i + 1], next) {
                let at = u16::try_from(out.len()).ok()?;
                out.push(fused);
                map[i] = at;
                map[i + 1] = at;
                i += 2;
                continue;
            }
        }
        let at = u16::try_from(out.len()).ok()?;
        out.push(raw[i]);
        map[i] = at;
        i += 1;
    }
    map[n] = u16::try_from(out.len()).ok()?;
    for op in &mut out {
        if jump_target_tag(op.tag()) {
            *op = with_imm(*op, map[usize::from(op.imm())]);
        }
    }
    Some(out)
}

/// Compiles `ops` into `out`; false when a register or target does not fit the packed form.
pub(super) fn compile(ops: &[Op], out: &mut Vec<FastOp>) -> bool {
    out.clear();
    if ops.len() > u16::MAX as usize {
        return false;
    }
    let mut raw = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().copied().enumerate() {
        match encode(op, idx as u16) {
            Some(fast) => raw.push(fast),
            None => {
                out.clear();
                return false;
            }
        }
    }
    if !spans_supported(&raw) {
        out.clear();
        return false;
    }
    // Escape ops index the wide stream by original op index, so keep this stream unfused:
    // `vm::run` only calls the packed loop when its length matches the wide op count.
    if raw.iter().any(needs_wide) {
        *out = raw;
        return true;
    }
    match fuse_ops(&raw) {
        Some(fused) => {
            *out = fused;
            true
        }
        None => {
            out.clear();
            false
        }
    }
}

/// True when the packed op still needs its original `Op` at run time: the cold escape hatches,
/// which re-read it, and an unknown `VecBin`/`VecUn` opcode. Masked ALU forms and derivatives
/// rebuild from the packed fields, so they stay compactable.
#[inline(always)]
fn needs_wide(fast: &FastOp) -> bool {
    match fast.tag() {
        Tag::Slow | Tag::Sample | Tag::RareMath => true,
        // `VecBin`/`VecUn` keep their opcode in `e`; every variant below the last has an inline
        // body in `run`, so only an unknown (future) opcode falls back to the wide stream.
        Tag::VecBin => u16::from(fast.e()) > VecBinOp::DivR as u16,
        Tag::VecUn => u16::from(fast.e()) > VecUnOp::Cos as u16,
        _ => false,
    }
}

/// True when `exec_uniform_span` can evaluate this tag on one `Lane4`. The span emitter only
/// admits these ops, so a `false` here means the stream must keep the wide interpreter.
#[inline(always)]
fn span_tag_supported(tag: u8) -> bool {
    matches!(
        tag,
        Tag::Mov
            | Tag::LoadConst
            | Tag::Add
            | Tag::Sub
            | Tag::Mul
            | Tag::Div
            | Tag::MulAdd
            | Tag::Neg
            | Tag::Min
            | Tag::Max
            | Tag::Sqrt
            | Tag::Rsqrt
            | Tag::Abs
            | Tag::Floor
            | Tag::Fract
            | Tag::Dot3
            | Tag::Cross3
            | Tag::Reflect3
            | Tag::Smoothstep
            | Tag::UnaryMath
            | Tag::SinCos
            | Tag::BinaryMath
            | Tag::Lt
            | Tag::Le
            | Tag::Gt
            | Tag::Ge
            | Tag::Eq
            | Tag::Ne
            | Tag::VecMov
            | Tag::VecBin
            | Tag::VecBinS
            | Tag::VecUn
            | Tag::VecFmaddS
            | Tag::VecFmadd
            | Tag::VecFmsubS
            | Tag::VecMixS
            | Tag::VecClampS
    )
}

/// True when every `UniformSpan` in `ops` stays in bounds and encloses supported, non-nested ops.
fn spans_supported(ops: &[FastOp]) -> bool {
    let mut pc = 0usize;
    while pc < ops.len() {
        if ops[pc].tag() == Tag::UniformSpan {
            let len = usize::from(ops[pc].imm());
            let Some(span) = ops.get(pc + 1..pc + 1 + len) else {
                return false;
            };
            if span
                .iter()
                .any(|op| op.tag() == Tag::UniformSpan || !span_tag_supported(op.tag()))
            {
                return false;
            }
            pc += 1 + len;
        } else {
            pc += 1;
        }
    }
    true
}

/// Lowers `ops` into a self-contained packed stream for `CompiledShader::compact_for_program`.
/// `None` when an op cannot encode compactly or still needs the wide stream, so the caller keeps
/// `ops` and the VM's `sync_fast` path; a lowered program never reads `slow_ops`.
pub(crate) fn try_lower(ops: &[Op]) -> Option<Box<[FastOp]>> {
    if ops.len() > u16::MAX as usize {
        return None;
    }
    let mut raw = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().copied().enumerate() {
        let fast = encode(op, idx as u16)?;
        if needs_wide(&fast) {
            return None;
        }
        raw.push(fast);
    }
    if !spans_supported(&raw) {
        return None;
    }
    let fused = fuse_ops(&raw)?;
    Some(fused.into_boxed_slice())
}

/// A comparison tag byte back to `CmpOp`.
#[inline(always)]
pub(super) fn cmp_from(v: u8) -> CmpOp {
    match v {
        0 => CmpOp::Lt,
        1 => CmpOp::Le,
        2 => CmpOp::Gt,
        3 => CmpOp::Ge,
        4 => CmpOp::Eq,
        _ => CmpOp::Ne,
    }
}

/// A comparison tag byte straight to its lane mask, without the intermediate `CmpOp`.
#[inline(always)]
fn cmp_mask_byte(code: u8, a: Lane16, b: Lane16) -> Lane16 {
    match code {
        0 => a.lt(b),
        1 => a.le(b),
        2 => a.gt(b),
        3 => a.ge(b),
        4 => a.eq(b),
        _ => a.ne(b),
    }
}

/// `a0*b0 + a1*b1 + a2*b2` as three independent multiplies and two adds: `mul + add + add` is a
/// 10-cycle critical path where the three-deep chain `a2.mul_add(b2, a1.mul_add(b1, a0.mul(b0)))`
/// is 12 and serialised every dot in a `6 ArgDot3 + 1 ReduceDot3` loop. The original
/// `(a0*b0 + a1*b1) + a2*b2` association keeps results bit-identical to the unfused build.
#[inline(always)]
fn dot3(a0: Lane4, b0: Lane4, a1: Lane4, b1: Lane4, a2: Lane4, b2: Lane4) -> Lane4 {
    a0.mul(b0).add(a1.mul(b1)).add(a2.mul(b2))
}

/// One-lane twin of `dot3` for the scalar uniform span.
#[inline(always)]
fn dot3_1(a0: f32, b0: f32, a1: f32, b1: f32, a2: f32, b2: f32) -> f32 {
    (a0 * b0 + a1 * b1) + a2 * b2
}

/// True when the `dst_len` destination slots avoid `dir..dir + 3` and `base..base + cand_len`,
/// using the byte-wrapping register offsets the fixed file truncates to.
fn dot3_disjoint(dst: u8, dir: u8, base: u8, dst_len: u8, cand_len: u8) -> bool {
    let hit = |start: u8, len: u8| {
        (0..dst_len).any(|k| (0..len).any(|j| dst.wrapping_add(k) == start.wrapping_add(j)))
    };
    !hit(dir, 3) && !hit(base, cand_len)
}

/// One `ArgDot3` quad with exactly four candidates and an already-loaded direction. `BARRIER`
/// keeps the seed/select stores that order the candidates in `arg_dot3_quad4`; the fused
/// `ArgDot3VecFmsub2` path stores its own results and skips them.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad4_dir<const BARRIER: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    dx: Lane4,
    dy: Lane4,
    dz: Lane4,
    b0: usize,
    b1: usize,
    b2: usize,
    o0: usize,
    base: u8,
    q: usize,
) -> (Lane4, Lane4, Lane4) {
    let mut bx = regs[b0].0[q];
    let mut by = regs[b1].0[q];
    let mut bz = regs[b2].0[q];
    let mut best = dot3(dx, bx, dy, by, dz, bz);
    // Store the seed score into the (disjoint) destination: the store depends on `best` and
    // orders the first candidate's loads after it, so the two dots are not live together.
    if BARRIER {
        regs[o0].0[q] = best;
    }
    macro_rules! step {
        ($off:expr, $last:expr) => {{
            let c0 = usize::from(base.wrapping_add($off));
            let c1 = usize::from(base.wrapping_add($off).wrapping_add(1));
            let c2 = usize::from(base.wrapping_add($off).wrapping_add(2));
            let (cx, cy, cz) = (regs[c0].0[q], regs[c1].0[q], regs[c2].0[q]);
            let dot = dot3(dx, cx, dy, cy, dz, cz);
            let m = dot.gt(best);
            bx = Lane4::select(m, cx, bx);
            by = Lane4::select(m, cy, by);
            bz = Lane4::select(m, cz, bz);
            if !$last {
                // `select(m, dot, best)` equals `best.max(dot)` bit for bit, including NaN and
                // ties.
                best = Lane4::select(m, dot, best);
                // One store depending on all three selects keeps them in this step.
                if BARRIER {
                    regs[o0].0[q] = bx.xor(by).xor(bz);
                }
            }
        }};
    }
    step!(3u8, false);
    step!(6u8, false);
    step!(9u8, true);
    let _ = best;
    (bx, by, bz)
}

/// One `ArgDot3` quad with exactly four candidates: `base` and `base + 3/6/9`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad4(
    regs: &mut [Lane16; FAST_REG_CAP],
    d0: usize,
    d1: usize,
    d2: usize,
    b0: usize,
    b1: usize,
    b2: usize,
    o0: usize,
    base: u8,
    q: usize,
) -> (Lane4, Lane4, Lane4) {
    let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
    arg_dot3_quad4_dir::<true>(regs, dx, dy, dz, b0, b1, b2, o0, base, q)
}

/// Hot self-seeded `ArgDot3` (`score == SELF_SEED_SCORE`, `cmp == Gt`) with four candidates:
/// the inner scan is unrolled and each step selects on `dot > best`. A dead quad keeps its old
/// lanes exactly as the general body skips it; only a count other than four uses that body.
#[inline(always)]
fn arg_dot3_quads(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    let (d0, d1, d2) = (
        usize::from(dir),
        usize::from(dir.wrapping_add(1)),
        usize::from(dir.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    macro_rules! quad_fast {
        ($q:expr) => {{
            let q = $q;
            let (bx, by, bz) = arg_dot3_quad4(regs, d0, d1, d2, b0, b1, b2, o0, base, q);
            regs[o0].0[q] = bx;
            regs[o1].0[q] = by;
            regs[o2].0[q] = bz;
        }};
    }
    if all_active {
        quad_fast!(0);
        quad_fast!(1);
        quad_fast!(2);
        quad_fast!(3);
        return;
    }
    if active.0[0].mask_any() {
        quad_fast!(0);
    }
    if active.0[1].mask_any() {
        quad_fast!(1);
    }
    if active.0[2].mask_any() {
        quad_fast!(2);
    }
    if active.0[3].mask_any() {
        quad_fast!(3);
    }
}

/// Picks `min(acc, dot)` or `max(acc, dot)` with the same NaN/tie rule as `Lane4::min`/`max`.
#[inline(always)]
fn reduce_pick<const IS_MIN: bool>(acc: Lane4, dot: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if IS_MIN {
            acc.min(dot)
        } else {
            acc.max(dot)
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let m = if IS_MIN { dot.lt(acc) } else { dot.gt(acc) };
        Lane4::select(m, dot, acc)
    }
}

/// One `ReduceDot3` quad with exactly four candidates.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_quad4<const IS_MIN: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    d0: usize,
    d1: usize,
    d2: usize,
    b0: usize,
    b1: usize,
    b2: usize,
    out: usize,
    base: u8,
    q: usize,
) -> Lane4 {
    let (x, y, z) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
    let mut acc = dot3(x, regs[b0].0[q], y, regs[b1].0[q], z, regs[b2].0[q]);
    macro_rules! step {
        ($off:expr, $store:expr) => {{
            let c0 = usize::from(base.wrapping_add($off));
            let c1 = usize::from(base.wrapping_add($off).wrapping_add(1));
            let c2 = usize::from(base.wrapping_add($off).wrapping_add(2));
            let dot = dot3(x, regs[c0].0[q], y, regs[c1].0[q], z, regs[c2].0[q]);
            acc = reduce_pick::<IS_MIN>(acc, dot);
            if $store {
                regs[out].0[q] = acc;
            }
        }};
    }
    step!(3u8, true);
    step!(6u8, true);
    step!(9u8, false);
    acc
}

/// Outlined `ReduceDot3` with four candidates: every quad is scanned and a dead quad selects its
/// old value back. Other counts use the general body.
#[inline(always)]
fn reduce_dot3_quads<const IS_MIN: bool>(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    let (d0, d1, d2) = (
        usize::from(dir),
        usize::from(dir.wrapping_add(1)),
        usize::from(dir.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let out = usize::from(dst);
    macro_rules! quad_fast {
        ($q:expr) => {{
            let q = $q;
            let acc = reduce_dot3_quad4::<IS_MIN>(regs, d0, d1, d2, b0, b1, b2, out, base, q);
            regs[out].0[q] = acc;
        }};
    }
    if all_active {
        quad_fast!(0);
        quad_fast!(1);
        quad_fast!(2);
        quad_fast!(3);
        return;
    }
    if active.0[0].mask_any() {
        quad_fast!(0);
    }
    if active.0[1].mask_any() {
        quad_fast!(1);
    }
    if active.0[2].mask_any() {
        quad_fast!(2);
    }
    if active.0[3].mask_any() {
        quad_fast!(3);
    }
}

/// Splits the register file into the two sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
fn sample_window(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: usize,
    u: usize,
    v: usize,
) -> Option<(&Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    if end > FAST_REG_CAP || (dst..end).contains(&u) || (dst..end).contains(&v) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let u_ref: &Lane16 = if u < dst {
        head.get(u)?
    } else {
        tail.get(u - end)?
    };
    let v_ref: &Lane16 = if v < dst {
        head.get(v)?
    } else {
        tail.get(v - end)?
    };
    Some((u_ref, v_ref, out))
}

/// Splits the register file into four sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_window4(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: usize,
    i0: usize,
    i1: usize,
    i2: usize,
    i3: usize,
) -> Option<(&Lane16, &Lane16, &Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    let overlaps = |i: usize| (dst..end).contains(&i);
    if end > FAST_REG_CAP || overlaps(i0) || overlaps(i1) || overlaps(i2) || overlaps(i3) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let r0: &Lane16 = if i0 < dst {
        head.get(i0)?
    } else {
        tail.get(i0 - end)?
    };
    let r1: &Lane16 = if i1 < dst {
        head.get(i1)?
    } else {
        tail.get(i1 - end)?
    };
    let r2: &Lane16 = if i2 < dst {
        head.get(i2)?
    } else {
        tail.get(i2 - end)?
    };
    let r3: &Lane16 = if i3 < dst {
        head.get(i3)?
    } else {
        tail.get(i3 - end)?
    };
    Some((r0, r1, r2, r3, out))
}

/// Samples `Tag::Sample2D` straight into `regs[dst..dst + 4]` when the inputs sit outside that
/// window and every lane is live. A partial batch, an overlapping input or a dead quad merges
/// through a temp, writing only active lanes so inactive lanes keep their earlier values.
#[inline(never)]
fn exec_sample_2d_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u8,
    u: u8,
    v: u8,
    sampler: u8,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, u_i, v_i) = (usize::from(dst), usize::from(u), usize::from(v));
    if all_active {
        if let Some((u_ref, v_ref, out)) = sample_window(regs, dst_i, u_i, v_i) {
            ctx.samplers
                .sample_2d_16(sampler, u_ref, v_ref, active, out);
            return;
        }
    }
    let mut out = [Lane16::zero(); 4];
    if let (Some(u_ref), Some(v_ref)) = (regs.get(u_i), regs.get(v_i)) {
        ctx.samplers
            .sample_2d_16(sampler, u_ref, v_ref, active, &mut out);
    } else {
        let (uv, vv) = (reg_at(&regs[..], u_i), reg_at(&regs[..], v_i));
        ctx.samplers
            .sample_2d_16(sampler, &uv, &vv, active, &mut out);
    }
    merge_sampled_window(&mut regs[..], dst_i, active, &out);
}

/// A uniform index register when every lane equals lane 0. NaN never matches, so it falls
/// through to the per-lane gather, which maps NaN to index 0 exactly as `exec_indexed` does.
#[inline(always)]
fn uniform_index(idx: Lane16) -> Option<f32> {
    let i0 = idx.0[0].to_f32s()[0];
    let s = Lane4::splat_f32(i0);
    let same = idx.0[0]
        .eq(s)
        .and(idx.0[1].eq(s))
        .and(idx.0[2].eq(s))
        .and(idx.0[3].eq(s));
    same.mask_all().then_some(i0)
}

/// Reads one fixed-file register, zero past the file, matching the wide slice's read.
#[inline(always)]
fn reg_at(regs: &[Lane16], i: usize) -> Lane16 {
    match regs.get(i) {
        Some(r) => *r,
        None => Lane16::zero(),
    }
}

/// `LoadUniformIndexed` with a uniform-index fast path; divergent indices gather per lane.
#[inline(never)]
fn exec_load_uniform_indexed(
    regs: &mut [Lane16; FAST_REG_CAP],
    uniforms: &[f32],
    dst: u8,
    index: u8,
    base: u16,
    stride: u8,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let len = u16::from(count);
    let idx = regs.rd(u16::from(index));
    if let Some(i0) = uniform_index(idx) {
        let k = index_clamp(i0, len);
        let off = usize::from(base) + k * usize::from(stride);
        let val = uniforms.get(off).copied().unwrap_or(0.0);
        regs.wr(u16::from(dst), Lane16::splat_f32(val));
        return;
    }
    let idxs = idx.to_array();
    let mut out = [0.0f32; 16];
    for (l, lane) in idxs.iter().enumerate() {
        let k = index_clamp(*lane, len);
        out[l] = uniforms
            .get(usize::from(base) + k * usize::from(stride))
            .copied()
            .unwrap_or(0.0);
    }
    regs.wr(u16::from(dst), Lane16::from_array(out));
}

/// `LoadRegIndexed` with the same uniform-index fast path over the fixed register file.
#[inline(never)]
fn exec_load_reg_indexed(
    regs: &mut [Lane16; FAST_REG_CAP],
    dst: u8,
    index: u8,
    base: u16,
    stride: u8,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let len = u16::from(count);
    let idx = regs.rd(u16::from(index));
    if let Some(i0) = uniform_index(idx) {
        let k = index_clamp(i0, len);
        let off = usize::from(base) + k * usize::from(stride);
        let val = reg_at(&*regs.0, off);
        regs.wr(u16::from(dst), val);
        return;
    }
    let idxs = idx.to_array();
    let mut out = [0.0f32; 16];
    for (l, lane) in idxs.iter().enumerate() {
        let k = index_clamp(*lane, len);
        let off = usize::from(base) + k * usize::from(stride);
        out[l] = regs.0.get(off).map_or(0.0, |r| r.0[l / 4].to_f32s()[l % 4]);
    }
    regs.wr(u16::from(dst), Lane16::from_array(out));
}

/// Copies `count` contiguous inputs into `dst..`; one call per packed load keeps the dispatch
/// loop small. The whole-window slice checks the input table once; a short table falls back to
/// the per-lane path so missing lanes splat zero like `Tag::LoadInput`.
#[inline(never)]
fn exec_vec_load(
    regs: &mut [Lane16; FAST_REG_CAP],
    inputs: &[Lane16],
    dst: u16,
    slot: usize,
    count: u8,
) {
    let mut regs = FastRegs(regs);
    let count = usize::from(count);
    if let Some(src) = inputs.get(slot..slot + count) {
        for (k, v) in src.iter().enumerate() {
            regs.wr(dst + k as u16, *v);
        }
        return;
    }
    for k in 0..count {
        let v = match inputs.get(slot + k) {
            Some(v) => *v,
            None => Lane16::zero(),
        };
        regs.wr(dst + k as u16, v);
    }
}

/// `LoadInput` followed by `StoreOutput` of that register: the loaded value goes straight to the
/// output slot while the register write stays observable.
#[inline(never)]
fn exec_load_input_store_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let value = match ctx.inputs.get(usize::from(op.imm())) {
        Some(v) => *v,
        None => Lane16::zero(),
    };
    regs[usize::from(op.a())] = value;
    let slot = usize::from(op.b());
    if ctx.fragment {
        if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
            if all_active {
                out[slot % 4] = value;
            } else {
                let old = out[slot % 4];
                out[slot % 4] = Lane16::select(*active, value, old);
            }
        }
    } else if let Some(out) = outs.vert.as_mut().and_then(|out| out.get_mut(slot)) {
        *out = value;
    }
}

/// `VecLoadInput` and a `ReturnVec4` of its window, optionally with an intervening
/// `LoadInputStoreOutput` of a disjoint register: the returned lanes come straight from the
/// loaded inputs instead of round-tripping through the register file.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_vec_load_return_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if op.imm() & 1 != 0 {
        let mid = FastOp::new(
            Tag::LoadInputStoreOutput,
            op.c(),
            op.d(),
            0,
            0,
            0,
            u16::from(op.e()),
        );
        exec_load_input_store_fast(regs, ctx, outs, &masks.active, all_active, mid);
    }
    let dst = op.ra();
    let slot = usize::from(op.b());
    let full_return = ctx.fragment && (all_active || (sp == 0 && all_alive));
    if full_return {
        if let Some(out) = outs.frag.as_mut().and_then(|out| out.first_mut()) {
            let active = masks.active;
            for c in 0..4 {
                let v = ctx
                    .inputs
                    .get(slot + c)
                    .copied()
                    .unwrap_or_else(Lane16::zero);
                regs[usize::from((dst + c as u16) as u8)] = v;
                out[c] = if all_active {
                    v
                } else {
                    Lane16::select(active, v, out[c])
                };
            }
            return ExitState {
                all_alive,
                all_active,
                stop: true,
            };
        }
        exec_vec_load(regs, ctx.inputs, dst, slot, 4);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    exec_vec_load(regs, ctx.inputs, dst, slot, 4);
    let ret = FastOp::new(Tag::ReturnVec4, op.a(), 0, 0, 0, 0, 0);
    exec_return_vec4_slow(regs, ctx, outs, masks, ret, sp, all_alive, all_active)
}

/// Writes `count` contiguous registers to their output slots with the scalar `StoreOutput` lane
/// masking: a fragment store keeps an inactive lane's earlier value, a vertex store replaces it.
#[inline(never)]
fn exec_vec_store(
    regs: &[Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let fragment = ctx.fragment;
    let src = op.ra();
    let slot = usize::from(op.imm());
    let count = op.b();
    for k in 0..count {
        let value = regs[usize::from((src + u16::from(k)) as u8)];
        if fragment {
            let s = slot + usize::from(k);
            if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(s / 4)) {
                if all_active {
                    out[s % 4] = value;
                } else {
                    let old = out[s % 4];
                    out[s % 4] = Lane16::select(*active, value, old);
                }
            }
        } else if let Some(out) = outs
            .vert
            .as_mut()
            .and_then(|out| out.get_mut(slot + usize::from(k)))
        {
            *out = value;
        }
    }
}

/// Writes a zero register for a missing builtin/input slot; outlined so `run` carries no zero
/// `v128.const` across its loop (which V8 would spill to the stack).
#[inline(never)]
fn exec_zero_fast(regs: &mut [Lane16; FAST_REG_CAP], dst: u8) {
    let mut regs = FastRegs(regs);
    regs.wr(u16::from(dst), Lane16::zero());
}

/// Rebuilds the wide vector op for the packed forms that share `exec_vec_op`: the `StepR`/`DivR`
/// elementwise forms, the masked `fmadd` scalar, and the fallback when a count exceeds four.
#[inline(never)]
fn exec_vec_op_fast(regs: &mut [Lane16], active: &Lane16, op: FastOp, all_active: bool) {
    let original = match op.tag() {
        Tag::VecMaskedFmaddS => Op::VecMaskedFmaddS {
            count: op.e(),
            dst: op.ra(),
            a: op.rb(),
            s: op.rc(),
            c: op.rd(),
        },
        Tag::VecMaskedMov => Op::VecMaskedMov {
            count: op.d(),
            dst: op.ra(),
            src: op.rb(),
        },
        Tag::VecMov => Op::VecMov {
            count: op.d(),
            dst: op.ra(),
            src: op.rb(),
        },
        Tag::VecBinS => Op::VecBinS {
            op: bin_from(op.re()),
            count: op.d(),
            dst: op.ra(),
            a: op.rb(),
            s: op.rc(),
        },
        Tag::VecBin => Op::VecBin {
            op: bin_from(op.re()),
            count: op.d(),
            dst: op.ra(),
            a: op.rb(),
            b: op.rc(),
        },
        Tag::VecFmaddS => Op::VecFmaddS {
            count: op.e(),
            dst: op.ra(),
            a: op.rb(),
            s: op.rc(),
            c: op.rd(),
        },
        Tag::VecFmsubS => Op::VecFmsubS {
            count: op.e(),
            dst: op.ra(),
            a: op.rb(),
            s: op.rc(),
            c: op.rd(),
        },
        Tag::VecFmadd => Op::VecFmadd {
            count: op.e(),
            dst: op.ra(),
            a: op.rb(),
            b: op.rc(),
            c: op.rd(),
        },
        Tag::VecSelect => Op::VecSelect {
            count: op.e(),
            dst: op.ra(),
            cond: op.rb(),
            t: op.rc(),
            f: op.rd(),
        },
        Tag::VecUn => Op::VecUn {
            op: un_from(op.re()),
            count: op.d(),
            dst: op.ra(),
            src: op.rb(),
        },
        Tag::VecMixS => Op::VecMixS {
            dst: op.ra(),
            a: op.rb(),
            b: op.rc(),
            t: op.rd(),
            count: op.e(),
        },
        Tag::VecClampS => Op::VecClampS {
            dst: op.ra(),
            src: op.rb(),
            lo: op.rc(),
            hi: op.rd(),
            count: op.e(),
        },
        _ => Op::VecBin {
            op: bin_from(op.re()),
            count: op.d(),
            dst: op.ra(),
            a: op.rb(),
            b: op.rc(),
        },
    };
    exec_vec_op(regs, original, active, all_active);
}

/// `VecMaskedFmaddS` direct path for counts up to four: one fused multiply-add per register
/// with the active mask applied in place. Partial overlapping windows, `s` inside the window
/// and counts above four keep the shared wide body.
#[inline(never)]
fn exec_vec_masked_fmadd_s_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let count = op.e();
    if count == 0 {
        return;
    }
    let (dst, a, s, c) = (op.ra(), op.rb(), op.rc(), op.rd());
    let count_i = usize::from(count);
    let dst_i = usize::from(dst);
    let dst_end = dst_i + count_i;
    let partial_overlap = |r: u16| {
        let r = usize::from(r);
        r != dst_i && r < dst_end && r + count_i > dst_i
    };
    let s_i = usize::from(s);
    if count > 4 || partial_overlap(a) || partial_overlap(c) || (s_i >= dst_i && s_i < dst_end) {
        exec_vec_op_fast(&mut regs[..], active, op, all_active);
        return;
    }
    let mut regs = FastRegs(regs);
    let sv = regs.rd(s);
    unroll4!(
        count,
        |k| {
            let av = regs.rd(a + k);
            let cv = regs.rd(c + k);
            let v = av.mul_add(sv, cv);
            let out = if all_active {
                v
            } else {
                Lane16::select(*active, v, regs.rd(dst + k))
            };
            regs.wr(dst + k, out);
        },
        {}
    );
}

/// One `VecBinOp` over one scalar lane, matching `vm::bin_apply` for the uniform-span path.
#[inline(always)]
fn bin_apply1(op: VecBinOp, a: f32, b: f32) -> f32 {
    match op {
        VecBinOp::Add => a + b,
        VecBinOp::Sub => a - b,
        VecBinOp::Mul => a * b,
        VecBinOp::Div => a / b,
        VecBinOp::Min => a.min(b),
        VecBinOp::Max => a.max(b),
        VecBinOp::Step => {
            if b >= a {
                1.0
            } else {
                0.0
            }
        }
        VecBinOp::StepR => {
            if a >= b {
                1.0
            } else {
                0.0
            }
        }
        VecBinOp::SubR => b - a,
        VecBinOp::DivR => b / a,
    }
}

/// Scalar wrappers around the `Lane4` transcendental polynomials for the uniform span. Each is
/// outlined so its constant vectors stay in its own frame instead of hoisting into
/// `exec_uniform_span`'s span loop and spilling there.
macro_rules! span_math {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name(x: f32) -> f32 {
            Lane4::splat_f32(x).$method().to_f32s()[0]
        }
    };
}
span_math!(span_sin, sin);
span_math!(span_cos, cos);
span_math!(span_exp2, exp2);
span_math!(span_log2, log2);
span_math!(span_asin, asin);
span_math!(span_acos, acos);
span_math!(span_tanh, tanh);
span_math!(span_tan, tan);
span_math!(span_atan, atan);
span_math!(span_sinh, sinh);
span_math!(span_cosh, cosh);
span_math!(span_exp, exp);
span_math!(span_log, log);

/// Dispatches one packed unary transcendental opcode to its scalar `Lane4` wrapper.
#[inline(never)]
fn span_unary(code: u8, x: f32) -> f32 {
    match code {
        0 => span_sin(x),
        1 => span_cos(x),
        2 => span_exp2(x),
        3 => span_log2(x),
        4 => span_asin(x),
        5 => span_acos(x),
        6 => span_tanh(x),
        7 => span_tan(x),
        8 => span_atan(x),
        9 => span_sinh(x),
        10 => span_cosh(x),
        11 => span_exp(x),
        _ => span_log(x),
    }
}

/// `sin` and `cos` of one scalar lane through the shared `Lane4` argument reduction. Writes
/// lane 0 of both destinations directly so the pair never returns through a stack slot.
#[inline(never)]
fn span_sincos(regs: &mut [Lane16; FAST_REG_CAP], sin_dst: u8, cos_dst: u8, x: f32) {
    let (s, c) = Lane4::splat_f32(x).sin_cos();
    let s = Lane4::splat_f32(s.to_f32s()[0]);
    let c = Lane4::splat_f32(c.to_f32s()[0]);
    regs[usize::from(sin_dst)].0[0] = s;
    regs[usize::from(cos_dst)].0[0] = c;
}

/// Scalar `pow` through the `Lane4` polynomial.
#[inline(never)]
fn span_pow(a: f32, b: f32) -> f32 {
    Lane4::splat_f32(a).pow(Lane4::splat_f32(b)).to_f32s()[0]
}

/// Scalar `atan2` through the `Lane4` polynomial.
#[inline(never)]
fn span_atan2(a: f32, b: f32) -> f32 {
    Lane4::splat_f32(a).atan2(Lane4::splat_f32(b)).to_f32s()[0]
}

/// One `VecUnOp` over one scalar lane. The transcendentals keep the `Lane4` polynomials so a
/// uniform span stays bit-identical to the 16-wide path; every other op is plain `f32`.
#[inline(always)]
fn un_apply1(op: VecUnOp, a: f32) -> f32 {
    match op {
        VecUnOp::Neg => -a,
        VecUnOp::Abs => a.abs(),
        VecUnOp::Sqrt => a.sqrt(),
        VecUnOp::Floor => a.floor(),
        VecUnOp::Fract => fract1(a),
        VecUnOp::Exp => span_exp(a),
        VecUnOp::Exp2 => span_exp2(a),
        VecUnOp::Sin => span_sin(a),
        VecUnOp::Cos => span_cos(a),
    }
}

/// GLSL `fract` on one lane, spelled exactly as `Lane4::fract`.
#[inline(always)]
fn fract1(a: f32) -> f32 {
    (a - a.floor()).min(f32::from_bits(0x3F7F_FFFF))
}

/// `a * b + c` with the rounding `Lane16::mul_add` uses: one FMA on host and under
/// `+relaxed-simd`, a separate multiply and add under plain `+simd128`, so the scalar span
/// stays bit-identical to the 16-wide path on every target.
#[inline(always)]
fn madd1(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(all(target_arch = "wasm32", not(target_feature = "relaxed-simd")))]
    {
        a * b + c
    }
    #[cfg(not(all(target_arch = "wasm32", not(target_feature = "relaxed-simd"))))]
    {
        a.mul_add(b, c)
    }
}

/// A comparison result as the VM's all-ones/zero lane mask, matching `Lane4`'s `cmp2`.
#[inline(always)]
fn cmp1(cond: bool) -> f32 {
    let mask: i32 = -(cond as i32);
    f32::from_bits(mask as u32)
}

/// One scalar comparison on lane 0, outlined so its mask constants stay out of the span loop.
#[inline(never)]
fn span_cmp(tag: u8, a: f32, b: f32) -> f32 {
    let cond = match tag {
        Tag::Lt => a < b,
        Tag::Le => a <= b,
        Tag::Gt => a > b,
        Tag::Ge => a >= b,
        Tag::Eq => a == b,
        _ => a != b,
    };
    cmp1(cond)
}

#[inline(always)]
fn span_get(regs: &[Lane16; FAST_REG_CAP], r: u16) -> f32 {
    regs[usize::from(r as u8)].0[0].to_f32s()[0]
}

#[inline(always)]
fn span_put(regs: &mut [Lane16; FAST_REG_CAP], r: u16, v: f32) {
    regs[usize::from(r as u8)].0[0] = Lane4::splat_f32(v);
}

/// Three-lane vector op on scalar lane 0, outlined to keep the span loop free of three-register
/// live sets.
#[inline(never)]
fn span_vec3_op(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Cross3 => {
            let (a, b, d) = (op.rb(), op.rc(), op.ra());
            let (a0, a1, a2) = (
                span_get(regs, a),
                span_get(regs, a.wrapping_add(1)),
                span_get(regs, a.wrapping_add(2)),
            );
            let (b0, b1, b2) = (
                span_get(regs, b),
                span_get(regs, b.wrapping_add(1)),
                span_get(regs, b.wrapping_add(2)),
            );
            span_put(regs, d, a1 * b2 - a2 * b1);
            span_put(regs, d.wrapping_add(1), a2 * b0 - a0 * b2);
            span_put(regs, d.wrapping_add(2), a0 * b1 - a1 * b0);
        }
        Tag::Reflect3 => {
            let (i, n, d) = (op.rb(), op.rc(), op.ra());
            let (i0, i1, i2) = (
                span_get(regs, i),
                span_get(regs, i.wrapping_add(1)),
                span_get(regs, i.wrapping_add(2)),
            );
            let (n0, n1, n2) = (
                span_get(regs, n),
                span_get(regs, n.wrapping_add(1)),
                span_get(regs, n.wrapping_add(2)),
            );
            let s = 2.0 * ((n0 * i0 + n1 * i1) + n2 * i2);
            span_put(regs, d, i0 - s * n0);
            span_put(regs, d.wrapping_add(1), i1 - s * n1);
            span_put(regs, d.wrapping_add(2), i2 - s * n2);
        }
        Tag::Smoothstep => {
            let flags = op.imm() as u8;
            let (x, e0, e1) = (op.rb(), op.rc(), op.rd());
            let lane = |base: u16, bit: u8, k: u16| -> u16 {
                if flags & bit != 0 {
                    base
                } else {
                    base.wrapping_add(k)
                }
            };
            for k in 0..u16::from(op.e()) {
                let num = span_get(regs, lane(x, 0b100, k)) - span_get(regs, lane(e0, 0b1, k));
                let d = span_get(regs, lane(e1, 0b10, k));
                let raw = if flags & 0b1000 != 0 {
                    num * d
                } else {
                    num / (d - span_get(regs, lane(e0, 0b1, k)))
                };
                #[allow(clippy::manual_clamp)]
                let t = raw.max(0.0).min(1.0);
                span_put(regs, op.ra().wrapping_add(k), t * t * (3.0 - 2.0 * t));
            }
        }
        _ => {}
    }
}

/// Multi-lane vector ops on scalar lane 0, outlined so their lane loops stay out of the span
/// dispatch frame.
#[inline(never)]
fn span_vec_op(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Dot3 => {
            let (a, b) = (op.rb(), op.rc());
            let v = dot3_1(
                span_get(regs, a),
                span_get(regs, b),
                span_get(regs, a.wrapping_add(1)),
                span_get(regs, b.wrapping_add(1)),
                span_get(regs, a.wrapping_add(2)),
                span_get(regs, b.wrapping_add(2)),
            );
            span_put(regs, op.ra(), v);
        }
        Tag::VecMov => {
            for i in 0..op.rd() {
                let v = span_get(regs, op.rb().wrapping_add(i));
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecBin => {
            let opcode = bin_from(op.re());
            for i in 0..op.rd() {
                let v = bin_apply1(
                    opcode,
                    span_get(regs, op.rb().wrapping_add(i)),
                    span_get(regs, op.rc().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecBinS => {
            let opcode = bin_from(op.re());
            let s = span_get(regs, op.rc());
            for i in 0..op.rd() {
                let v = bin_apply1(opcode, span_get(regs, op.rb().wrapping_add(i)), s);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecUn => {
            let opcode = un_from(op.re());
            for i in 0..op.rd() {
                let v = un_apply1(opcode, span_get(regs, op.rb().wrapping_add(i)));
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmaddS => {
            let s = span_get(regs, op.rc());
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    s,
                    span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmadd => {
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    span_get(regs, op.rc().wrapping_add(i)),
                    span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecFmsubS => {
            let s = span_get(regs, op.rc());
            for i in 0..op.re() {
                let v = madd1(
                    span_get(regs, op.rb().wrapping_add(i)),
                    s,
                    -span_get(regs, op.rd().wrapping_add(i)),
                );
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecMixS => {
            let t = span_get(regs, op.rd());
            for i in 0..op.re() {
                let a = span_get(regs, op.rb().wrapping_add(i));
                let v = madd1(span_get(regs, op.rc().wrapping_add(i)) - a, t, a);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        Tag::VecClampS => {
            let (lo, hi) = (span_get(regs, op.rc()), span_get(regs, op.rd()));
            for i in 0..op.re() {
                let v = span_get(regs, op.rb().wrapping_add(i)).max(lo).min(hi);
                span_put(regs, op.ra().wrapping_add(i), v);
            }
        }
        _ => {}
    }
}

/// Broadcasts lane 0 of every register a span wrote into all four quads. The write ranges mirror
/// the supported span tags, so an unsupported tag stays untouched exactly as the evaluator left
/// it.
#[inline(never)]
fn span_splat_written(span: &[FastOp], regs: &mut [Lane16; FAST_REG_CAP]) {
    macro_rules! splat {
        ($r:expr) => {{
            let r = usize::from(($r) as u8);
            let s = Lane4::splat_f32(regs[r].0[0].to_f32s()[0]);
            regs[r] = Lane16([s; 4]);
        }};
    }
    macro_rules! splat_range {
        ($base:expr, $count:expr) => {{
            for i in 0..$count {
                splat!($base.wrapping_add(u16::from(i)));
            }
        }};
    }
    for op in span {
        match op.tag() {
            Tag::SinCos => {
                splat!(op.ra());
                splat!(op.rb());
            }
            Tag::Cross3 | Tag::Reflect3 => splat_range!(op.ra(), 3u8),
            Tag::Smoothstep => splat_range!(op.ra(), op.e()),
            Tag::VecMov | Tag::VecBin | Tag::VecBinS | Tag::VecUn => {
                splat_range!(op.ra(), op.rd())
            }
            Tag::VecFmaddS | Tag::VecFmadd | Tag::VecFmsubS | Tag::VecMixS | Tag::VecClampS => {
                splat_range!(op.ra(), op.re())
            }
            tag if span_tag_supported(tag) => splat!(op.ra()),
            _ => {}
        }
    }
}

/// Executes one statically uniform span on scalar `f32` lane 0 and splats every register it wrote.
/// The span is pure and lane-wise, so one lane gives the same bits as four `Lane16` quads; only
/// the transcendentals keep a `Lane4` so their polynomials round identically. The `Tag::Slow` arm
/// below is the second call site that keeps `wasm-opt -O3` from inlining this.
#[inline(never)]
fn exec_uniform_span(span: &[FastOp], const_pool: &[u32], regs: &mut [Lane16; FAST_REG_CAP]) {
    // Lane 0 of every written register lives in quad 0 of its slot; the other quads stay stale
    // until `span_splat_written` broadcasts lane 0 once after the span. The `as u8` mirrors
    // `FastRegs`' truncating index so a hand-built stream cannot panic here.
    macro_rules! get {
        ($r:expr) => {{
            let r = usize::from(($r) as u8);
            regs[r].0[0].to_f32s()[0]
        }};
    }
    macro_rules! put {
        ($r:expr, $v:expr) => {{
            let r = usize::from(($r) as u8);
            regs[r].0[0] = Lane4::splat_f32($v);
        }};
    }
    for op in span {
        match op.tag() {
            Tag::Mov => {
                let v = get!(op.rb());
                put!(op.ra(), v);
            }
            Tag::LoadConst => {
                let bits = const_pool.get(op.imm() as usize).copied().unwrap_or(0);
                put!(op.ra(), f32::from_bits(bits));
            }
            Tag::Add => {
                let v = get!(op.rb()) + get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Sub => {
                let v = get!(op.rb()) - get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Mul => {
                let v = get!(op.rb()) * get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::Div => {
                let v = get!(op.rb()) / get!(op.rc());
                put!(op.ra(), v);
            }
            Tag::MulAdd => {
                let v = madd1(get!(op.rb()), get!(op.rc()), get!(op.rd()));
                put!(op.ra(), v);
            }
            Tag::Neg => {
                let v = -get!(op.rb());
                put!(op.ra(), v);
            }
            Tag::Min => {
                let v = get!(op.rb()).min(get!(op.rc()));
                put!(op.ra(), v);
            }
            Tag::Max => {
                let v = get!(op.rb()).max(get!(op.rc()));
                put!(op.ra(), v);
            }
            Tag::Sqrt => {
                let v = get!(op.rb()).sqrt();
                put!(op.ra(), v);
            }
            Tag::Rsqrt => {
                let v = 1.0 / get!(op.rb()).sqrt();
                put!(op.ra(), v);
            }
            Tag::Abs => {
                let v = get!(op.rb()).abs();
                put!(op.ra(), v);
            }
            Tag::Floor => {
                let v = get!(op.rb()).floor();
                put!(op.ra(), v);
            }
            Tag::Fract => {
                let v = fract1(get!(op.rb()));
                put!(op.ra(), v);
            }
            Tag::Dot3
            | Tag::VecMov
            | Tag::VecBin
            | Tag::VecBinS
            | Tag::VecUn
            | Tag::VecFmaddS
            | Tag::VecFmadd
            | Tag::VecFmsubS
            | Tag::VecMixS
            | Tag::VecClampS => {
                span_vec_op(regs, *op);
            }
            Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => {
                span_vec3_op(regs, *op);
            }
            Tag::UnaryMath => {
                let v = span_unary(op.rc() as u8, get!(op.rb()));
                put!(op.ra(), v);
            }
            Tag::SinCos => {
                let x = get!(op.rc());
                span_sincos(regs, op.a(), op.b(), x);
            }
            Tag::BinaryMath => {
                let v = if op.rd() == 0 {
                    span_pow(get!(op.rb()), get!(op.rc()))
                } else {
                    span_atan2(get!(op.rb()), get!(op.rc()))
                };
                put!(op.ra(), v);
            }
            Tag::Lt | Tag::Le | Tag::Gt | Tag::Ge | Tag::Eq | Tag::Ne => {
                let v = span_cmp(op.tag(), get!(op.rb()), get!(op.rc()));
                put!(op.ra(), v);
            }
            _ => {}
        }
    }
    span_splat_written(span, regs);
}

/// A packed `VecBinOp` byte back to its opcode.
#[inline(always)]
fn bin_from(v: u16) -> VecBinOp {
    match v {
        0 => VecBinOp::Add,
        1 => VecBinOp::Sub,
        2 => VecBinOp::Mul,
        3 => VecBinOp::Div,
        4 => VecBinOp::Min,
        5 => VecBinOp::Max,
        6 => VecBinOp::Step,
        7 => VecBinOp::StepR,
        8 => VecBinOp::SubR,
        _ => VecBinOp::DivR,
    }
}

/// A packed `VecUnOp` byte back to its opcode.
#[inline(always)]
fn un_from(v: u16) -> VecUnOp {
    match v {
        0 => VecUnOp::Neg,
        1 => VecUnOp::Abs,
        2 => VecUnOp::Sqrt,
        3 => VecUnOp::Floor,
        4 => VecUnOp::Fract,
        5 => VecUnOp::Exp,
        6 => VecUnOp::Exp2,
        7 => VecUnOp::Sin,
        _ => VecUnOp::Cos,
    }
}

/// Unary, binary and paired transcendentals on the fixed register file: direct array borrows
/// avoid `SliceRegs` Option checks and the shadow frame on the hottest math path.
#[inline(never)]
fn exec_transcendental_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    binary: bool,
) {
    let mut regs = FastRegs(regs);
    if binary {
        exec_binary_transcendental(&mut regs, op.ra(), op.rb(), op.rc(), op.d() == 0, active);
        return;
    }
    match op.tag() {
        Tag::UnaryMath => match op.c() {
            0 => super::exec_unary_sin(&mut regs, op.ra(), op.rb(), active),
            1 => super::exec_unary_cos(&mut regs, op.ra(), op.rb(), active),
            code => exec_unary_transcendental(&mut regs, code, op.ra(), op.rb(), active),
        },
        Tag::SinCos => exec_sincos(&mut regs, op.ra(), op.rb(), op.rc(), active),
        _ => {}
    }
}

/// Integer bitwise ALU over the fixed register file: one SIMD `i32x4` pass per quad, kept
/// outlined so `run` carries no bitwise conversion or shift body.
#[inline(never)]
fn exec_bitwise_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let v = bit_bin_lanes(op.d(), regs.rd(op.rb()), regs.rd(op.rc()));
    regs.wr(op.ra(), v);
}

/// Rare math. Kept outlined so `run` carries no rare body.
#[inline(never)]
fn exec_math_fast(regs: &mut [Lane16; FAST_REG_CAP], ctx: &Ctx<'_>, slow_ops: &[Op], op: FastOp) {
    match op.tag() {
        Tag::RareMath => {
            if let Some(&original) = slow_ops.get(op.imm() as usize) {
                exec_rare_math(&mut regs[..], original, ctx.deriv_scale);
            }
        }
        Tag::Mod => {
            let av = regs[usize::from(op.b())];
            let bv = regs[usize::from(op.c())];
            regs[usize::from(op.a())] = av.sub(bv.mul(av.div(bv).trunc()));
        }
        Tag::FloorMod => {
            let av = regs[usize::from(op.b())];
            let bv = regs[usize::from(op.c())];
            regs[usize::from(op.a())] = av.sub(bv.mul(av.div(bv).floor()));
        }
        Tag::Trunc => {
            regs[usize::from(op.a())] = regs[usize::from(op.b())].trunc();
        }
        _ => {}
    }
}

/// `SampleCubeLod` direct path: one `sample_cube_lod_16` call straight into the output window
/// when every lane is live and the direction/lod inputs do not overlap it; a partial batch
/// merges through a temp so inactive lanes keep their earlier values.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_lod_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u8,
    dir: u8,
    lod: u8,
    sampler: u8,
) {
    let all_active = active.mask_all();
    if !all_active && !active.mask_any() {
        return;
    }
    let dst_i = usize::from(dst);
    let dir_i = usize::from(dir);
    let (x_i, y_i, z_i) = (dir_i, dir_i.wrapping_add(1), dir_i.wrapping_add(2));
    let lod_i = usize::from(lod);
    if all_active {
        if let Some((x, y, z, lv, out)) = sample_window4(regs, dst_i, x_i, y_i, z_i, lod_i) {
            ctx.samplers
                .sample_cube_lod_16(usize::from(sampler), x, y, z, lv, active, out);
            return;
        }
    }
    let mut out = [Lane16::zero(); 4];
    if let (Some(x), Some(y), Some(z), Some(lv)) =
        (regs.get(x_i), regs.get(y_i), regs.get(z_i), regs.get(lod_i))
    {
        ctx.samplers
            .sample_cube_lod_16(usize::from(sampler), x, y, z, lv, active, &mut out);
    } else {
        let x = reg_at(&regs[..], x_i);
        let y = reg_at(&regs[..], y_i);
        let z = reg_at(&regs[..], z_i);
        let lv = reg_at(&regs[..], lod_i);
        ctx.samplers
            .sample_cube_lod_16(usize::from(sampler), &x, &y, &z, &lv, active, &mut out);
    }
    merge_sampled_window(&mut regs[..], dst_i, active, &out);
}

/// `TextureSize2D` direct path: uniform splats of the sampled texture size into `dst..dst+2`.
#[inline(never)]
fn texture_size_2d_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    dst: u8,
    sampler: u8,
    lod: u8,
) {
    let lod_i = regs[usize::from(lod)].0[0].to_f32s()[0] as i32;
    let (w, h) = ctx.samplers.texture_size_2d(sampler, lod_i);
    let dst_i = usize::from(dst);
    regs[dst_i] = Lane16::splat_f32(w);
    regs[dst_i + 1] = Lane16::splat_f32(h);
}

/// `Sample2DLod`, `TexelFetch2D`, `SampleCubeLod` and `TextureSize2D`: direct sampler calls
/// without the cold `Tag::Sample` escape.
#[inline(never)]
fn exec_sampler_other_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    match op.tag() {
        Tag::Sample2DLod => exec_sample_lod_fast(
            &mut regs[..],
            ctx,
            active,
            all_active,
            op.ra(),
            op.rb(),
            op.rc(),
            op.d(),
            op.re(),
        ),
        Tag::TexelFetch2D => exec_texel_fetch_fast(
            &mut regs[..],
            ctx,
            active,
            all_active,
            op.ra(),
            op.rb(),
            op.rc(),
            op.d(),
            op.re(),
        ),
        Tag::SampleCubeLod => {
            sample_cube_lod_fast(regs, ctx, active, op.a(), op.b(), op.c(), op.d());
        }
        Tag::TextureSize2D => {
            texture_size_2d_fast(regs, ctx, op.a(), op.b(), op.c());
        }
        _ => {}
    }
}

/// The cold `Tag::Sample` escape that re-reads its wide op from `slow_ops`.
#[inline(never)]
fn exec_sample_escape_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    slow_ops: &[Op],
    index: usize,
) {
    if let Some(&original) = slow_ops.get(index) {
        exec_sample(&mut regs[..], ctx, active, original);
    }
}

/// `Sample2DShadow` direct path: one sampler call merged into `dst` for the active lanes,
/// matching the cold escape's active-mask handling without the wide-op indirection.
#[inline(never)]
fn exec_sample_2d_shadow_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst, u, v, rz) = (
        usize::from(op.a()),
        usize::from(op.b()),
        usize::from(op.c()),
        usize::from(op.d()),
    );
    let value = ctx.samplers.sample_2d_shadow_16(
        usize::from(op.e()),
        &regs[u],
        &regs[v],
        &regs[rz],
        active,
    );
    regs[dst] = if all_active {
        value
    } else {
        Lane16::select(*active, value, regs[dst])
    };
}

/// The four-candidate self-seeded `ArgDot3` scan, shared by plain `ArgDot3` and
/// `ArgDot3VecFmsub` so the latter skips the eligibility tests and the wide fallback.
#[inline(never)]
fn exec_arg_dot3_quads_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    dst: u8,
    dir: u8,
    base: u8,
) {
    arg_dot3_quads(regs, active, all_active, dst, dir, base);
}

/// `Mul` followed by `Fract`, outlined so `run` carries neither the fract cap constant nor the
/// multiply's temporaries across its dispatch table.
#[inline(never)]
fn exec_mul_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let m = regs[usize::from(op.b())].mul(regs[usize::from(op.c())]);
    regs[usize::from(op.a())] = m;
    regs[usize::from(op.d())] = m.fract();
}

/// The non-sine `MulAdd + UnaryMath + Mul + Fract` chain, outlined so `run` carries neither the
/// unary dispatch nor the fract cap constant.
#[inline(never)]
fn exec_mul_add_unary_mul_fract_other_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    code: u8,
) {
    let mut regs = FastRegs(regs);
    let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
    regs.wr(op.ra(), v);
    exec_unary_transcendental(
        &mut regs,
        code,
        u16::from(op.e()),
        u16::from(op.a()),
        active,
    );
    let m = regs.rd(op.re()).mul(regs.rd(u16::from(op.imm() as u8)));
    regs.wr(op.ra(), m);
    regs.wr(op.re(), m.fract());
}

/// Test reference for `sin_fast_v128`'s polynomial: `Lane4::sin` already picks that arm under the
/// same `+-65_536` bound, so the VM calls `Lane4::sin` directly.
#[cfg(test)]
#[inline(always)]
fn sin_fast_lane4(x: Lane4) -> Lane4 {
    const FRAC_1_PI: f32 = core::f32::consts::FRAC_1_PI;
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    let inv_pi = Lane4::splat_f32(FRAC_1_PI);
    let pi_1 = Lane4::splat_f32(PI_1);
    let pi_2 = Lane4::splat_f32(PI_2);
    let pi_3 = Lane4::splat_f32(PI_3);
    let c1 = Lane4::splat_f32(C1);
    let c3 = Lane4::splat_f32(C3);
    let c5 = Lane4::splat_f32(C5);
    let c7 = Lane4::splat_f32(C7);
    let zero = Lane4::splat_f32(0.0);
    let k = x.mul(inv_pi).round().add(zero);
    let mut r = x.sub(k.mul(pi_1));
    r = r.sub(k.mul(pi_2));
    r = r.sub(k.mul(pi_3));
    let r2 = r.mul(r);
    let r4 = r2.mul(r2);
    let p = r4.mul_add(c7.mul_add(r2, c5), c3.mul_add(r2, c1));
    let y = r.mul(p);
    // The sign flip is bit 0 of `k`: `k - 2 * round(k / 2)` is 0 or +-1, and `neg` flips it.
    let odd = k
        .sub(
            k.mul(Lane4::splat_f32(0.5))
                .round()
                .mul(Lane4::splat_f32(2.0)),
        )
        .ne(zero);
    Lane4::select(odd, y.neg(), y)
}

/// `a * b + c` with the same rounding as `math::madd` on this target.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_madd(a: v128, b: v128, c: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        f32x4_relaxed_madd(a, b, c)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        f32x4_add(f32x4_mul(a, b), c)
    }
}

/// Fast-range `sin` polynomial for one quad, bit-identical to `math`'s wasm `sin_fast_v128`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_fast_v128_local(x: v128) -> v128 {
    const C1: f32 = 0.999_999_2;
    const C3: f32 = -0.166_656_76;
    const C5: f32 = 0.008_313_191;
    const C7: f32 = -0.000_185_225_39;
    const PI_1: f32 = 3.140_625;
    const PI_2: f32 = 0.000_961_303_7;
    const PI_3: f32 = 6.349_878_8e-6;
    let k = f32x4_add(
        f32x4_nearest(f32x4_mul(x, f32x4_splat(core::f32::consts::FRAC_1_PI))),
        f32x4_splat(0.0),
    );
    let mut r = f32x4_sub(x, f32x4_mul(k, f32x4_splat(PI_1)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_2)));
    r = f32x4_sub(r, f32x4_mul(k, f32x4_splat(PI_3)));
    let r2 = f32x4_mul(r, r);
    let r4 = f32x4_mul(r2, r2);
    let p = sin_madd(
        r4,
        sin_madd(f32x4_splat(C7), r2, f32x4_splat(C5)),
        sin_madd(f32x4_splat(C3), r2, f32x4_splat(C1)),
    );
    let y = f32x4_mul(r, p);
    v128_xor(y, i32x4_shl(trunc_i32_bounded_v128(k), 31))
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_quad_fast_mask(x: v128, limit: v128) -> Lane4 {
    Lane4(f32x4_le(f32x4_abs(x), limit))
}

/// Slow `sin` for one quad outside the polynomial range, outlined with a register-width signature
/// so the hot caller needs no shadow-stack slot for a by-value `Lane16` argument.
#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
#[allow(improper_ctypes_definitions)]
#[cold]
#[inline(never)]
extern "C" fn sin_quad_exact(q: v128) -> v128 {
    Lane4::sin(Lane4(q)).0
}

/// Fast-range test over all four quads, shared by the whole-register sine paths.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_lane16_in_fast_range(v: Lane16) -> bool {
    let [q0, q1, q2, q3] = [v.0[0].0, v.0[1].0, v.0[2].0, v.0[3].0];
    let limit = f32x4_splat(65_536.0);
    sin_quad_fast_mask(q0, limit)
        .and(sin_quad_fast_mask(q1, limit))
        .and(sin_quad_fast_mask(q2, limit).and(sin_quad_fast_mask(q3, limit)))
        .mask_all()
}

/// In-range sine polynomial for all four quads, sharing one materialization of its constants.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_lane16_poly_fast(v: Lane16) -> Lane16 {
    let [q0, q1, q2, q3] = [v.0[0].0, v.0[1].0, v.0[2].0, v.0[3].0];
    Lane16([
        Lane4(sin_fast_v128_local(q0)),
        Lane4(sin_fast_v128_local(q1)),
        Lane4(sin_fast_v128_local(q2)),
        Lane4(sin_fast_v128_local(q3)),
    ])
}

/// Portable fast-range test: every lane is in range off wasm SIMD.
#[inline(always)]
fn sin_lane16_fast_range(v: Lane16) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        sin_lane16_in_fast_range(v)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let _ = v;
        true
    }
}

/// Portable in-range sine polynomial for the hot callers.
#[inline(always)]
fn sin_lane16_poly(v: Lane16) -> Lane16 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        sin_lane16_poly_fast(v)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.sin()
    }
}

/// `sin` of a whole 16-lane register: checks all four quads once so the fast polynomial shares
/// one materialization of its constants, falling back to `Lane4::sin` per quad outside the range.
#[cfg(test)]
#[inline(always)]
fn sin_lane16_fast(v: Lane16) -> Lane16 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if sin_lane16_in_fast_range(v) {
            return sin_lane16_poly_fast(v);
        }
        return Lane16([
            Lane4(sin_quad_exact(v.0[0].0)),
            Lane4(sin_quad_exact(v.0[1].0)),
            Lane4(sin_quad_exact(v.0[2].0)),
            Lane4(sin_quad_exact(v.0[3].0)),
        ]);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        v.sin()
    }
}

/// Exact-sine fallback for one all-active hash step, recomputing from the unchanged registers
/// so the hot path keeps no vector live across a call.
#[cold]
#[inline(never)]
fn exec_sin_mul_fract_exact_slow(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    let v = regs[b].mul_add(regs[c], regs[d]);
    let s = v.sin();
    let m = s.mul(regs[k]);
    regs[a] = m;
    regs[e] = m.fract();
}

/// One all-active `MulAddUnaryMulFract` hash step: the sine runs over the whole 16-lane register
/// so the fast path checks range and materializes constants once instead of per quad.
#[inline(never)]
fn exec_sin_mul_fract_active(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    let v = regs[b].mul_add(regs[c], regs[d]);
    if !sin_lane16_fast_range(v) {
        exec_sin_mul_fract_exact_slow(regs, op);
        return;
    }
    let s = sin_lane16_poly(v);
    let m = s.mul(regs[k]);
    regs[a] = m;
    regs[e] = m.fract();
}

/// Exact-sine fallback for `exec_scalar_sin_chain_fast`, recomputing the scalar op and
/// multiply-add from the unchanged registers so the hot path keeps no vector live across a call.
#[cold]
#[inline(never)]
fn exec_scalar_sin_chain_exact_slow(regs: &mut [Lane16; FAST_REG_CAP], op1: FastOp, op2: FastOp) {
    let kind = op1.e();
    let b = regs[usize::from(op1.b())];
    let c = regs[usize::from(op1.c())];
    let out = match kind {
        1 => b.mul(c),
        2 => b.add(c),
        _ => {
            let t = b.add(c);
            t.mul(regs[usize::from(op1.imm() as u8)])
        }
    };
    let write_reg = if kind == 3 { op1.d() } else { op1.a() };
    regs[usize::from(write_reg)] = out;
    let (a2, e2) = (op2.a(), op2.e());
    let (ob, oc, od, k) = (op2.b(), op2.c(), op2.d(), op2.imm() as u8);
    let v = regs[usize::from(ob)].mul_add(regs[usize::from(oc)], regs[usize::from(od)]);
    let s = v.sin();
    let m = s.mul(regs[usize::from(k)]);
    let fr = m.fract();
    regs[usize::from(a2)] = m;
    regs[usize::from(e2)] = fr;
}

/// Fast all-active form of a fused scalar op and safe-range sine step: the scalar result feeds
/// the sine's multiply-add directly and only the final register writes are stored.
#[inline(never)]
fn exec_scalar_sin_chain_fast(regs: &mut [Lane16; FAST_REG_CAP], op1: FastOp, op2: FastOp) {
    let kind = op1.e();
    let b = regs[usize::from(op1.b())];
    let c = regs[usize::from(op1.c())];
    let out = match kind {
        1 => b.mul(c),
        2 => b.add(c),
        _ => {
            let t = b.add(c);
            t.mul(regs[usize::from(op1.imm() as u8)])
        }
    };
    let write_reg = if kind == 3 { op1.d() } else { op1.a() };
    regs[usize::from(write_reg)] = out;
    let (a2, e2) = (op2.a(), op2.e());
    let (ob, oc, od, k) = (op2.b(), op2.c(), op2.d(), op2.imm() as u8);
    let vb = if ob == write_reg {
        out
    } else {
        regs[usize::from(ob)]
    };
    let vc = if oc == write_reg {
        out
    } else {
        regs[usize::from(oc)]
    };
    let vd = if od == write_reg {
        out
    } else {
        regs[usize::from(od)]
    };
    let v = vb.mul_add(vc, vd);
    if !sin_lane16_fast_range(v) {
        exec_scalar_sin_chain_exact_slow(regs, op1, op2);
        return;
    }
    let s = sin_lane16_poly(v);
    let m = s.mul(regs[usize::from(k)]);
    let fr = m.fract();
    regs[usize::from(a2)] = m;
    regs[usize::from(e2)] = fr;
}

/// Partial-active fallback for a fused scalar op and sine step: runs the scalar op exactly as the
/// unfused stream and then the existing masked sine step.
#[inline(never)]
fn exec_scalar_sin_chain_masked(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op1: FastOp,
    op2: FastOp,
) {
    let kind = op1.e();
    match kind {
        1 => {
            let b = regs[usize::from(op1.b())];
            let c = if op1.c() == op1.b() {
                b
            } else {
                regs[usize::from(op1.c())]
            };
            regs[usize::from(op1.a())] = b.mul(c);
        }
        2 => {
            let v = regs[usize::from(op1.b())].add(regs[usize::from(op1.c())]);
            regs[usize::from(op1.a())] = v;
        }
        _ => {
            let b = regs[usize::from(op1.b())];
            let c = if op1.c() == op1.b() {
                b
            } else {
                regs[usize::from(op1.c())]
            };
            let t = b.add(c);
            let a = op1.a();
            let bimm = op1.imm() as u8;
            let r = if bimm == a {
                t
            } else {
                regs[usize::from(bimm)]
            };
            regs[usize::from(a)] = t;
            regs[usize::from(op1.d())] = t.mul(r);
        }
    }
    exec_sin_mul_fract_masked_fast(regs, active, op2);
}

/// Partial-active form of `exec_sin_mul_fract_active`: dead quads keep the previous register
/// value, so each quad tests its own active mask before the sine.
#[inline(never)]
fn exec_sin_mul_fract_masked_fast(regs: &mut [Lane16; FAST_REG_CAP], active: &Lane16, op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        let s = if active.0[q].mask_any() {
            v.sin()
        } else {
            regs[e].0[q]
        };
        let m = s.mul(regs[k].0[q]);
        regs[a].0[q] = m;
        regs[e].0[q] = m.fract();
    }
}

/// Aliased form of `exec_sin_mul_fract_fast`: the intermediate muladd and sine results land in
/// registers, so a later operand that aliases them reads the sequential value.
#[inline(never)]
fn exec_sin_mul_fract_alias_fast(regs: &mut [Lane16; FAST_REG_CAP], active: &Lane16, op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let k = usize::from(op.imm() as u8);
    if active.mask_all() {
        for q in 0..4 {
            let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
            regs[a].0[q] = v;
            let s = v.sin();
            regs[e].0[q] = s;
            let m = s.mul(regs[k].0[q]);
            regs[a].0[q] = m;
            regs[e].0[q] = m.fract();
        }
        return;
    }
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        regs[a].0[q] = v;
        let s = if active.0[q].mask_any() {
            let s = v.sin();
            regs[e].0[q] = s;
            s
        } else {
            regs[e].0[q]
        };
        let m = s.mul(regs[k].0[q]);
        regs[a].0[q] = m;
        regs[e].0[q] = m.fract();
    }
}

/// Masked-quad form of `exec_mul_add_unary_sin_fast`: outlined so the all-active sine path keeps
/// its constants and register live range without the per-quad mask checks.
#[inline(never)]
fn exec_mul_add_unary_sin_masked(regs: &mut [Lane16; FAST_REG_CAP], active: &Lane16, op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    for q in 0..4 {
        let v = regs[b].0[q].mul_add(regs[c].0[q], regs[d].0[q]);
        regs[a].0[q] = v;
        if active.0[q].mask_any() {
            regs[e].0[q] = v.sin();
        }
    }
}

/// Exact-sine fallback for `exec_mul_add_unary_sin_fast`'s all-active path.
#[cold]
#[inline(never)]
fn exec_mul_add_unary_sin_exact_slow(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let v = regs[b].mul_add(regs[c], regs[d]);
    let s = v.sin();
    regs[a] = v;
    regs[e] = s;
}

/// `MulAdd` followed by `Sin` of its result: one pass over live quads keeps the multiply-add
/// value in a register instead of storing and reloading the destination.
#[inline(never)]
fn exec_mul_add_unary_sin_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    if !all_active {
        exec_mul_add_unary_sin_masked(regs, active, op);
        return;
    }
    let a = usize::from(op.a());
    let b = usize::from(op.b());
    let c = usize::from(op.c());
    let d = usize::from(op.d());
    let e = usize::from(op.e());
    let v = regs[b].mul_add(regs[c], regs[d]);
    if !sin_lane16_fast_range(v) {
        exec_mul_add_unary_sin_exact_slow(regs, op);
        return;
    }
    let s = sin_lane16_poly(v);
    regs[a] = v;
    regs[e] = s;
}

/// Two chained `ArgDot3VecFmsub` steps with the same base, scalar and mask: each quad runs
/// `dot -> fmsub -> dot -> fmsub` in registers and skips the overwritten intermediate dot.
#[inline(never)]
fn exec_arg_dot3_vec_fmsub2_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dot1, dot2, dir1, base) = (op.a(), op.b(), op.c(), op.d());
    let fdst1 = op.e();
    let fdst2 = op.imm() as u8;
    let s_reg = (op.imm() >> 8) as u8;
    let (d0, d1, d2) = (
        usize::from(dir1),
        usize::from(dir1.wrapping_add(1)),
        usize::from(dir1.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(base),
        usize::from(base.wrapping_add(1)),
        usize::from(base.wrapping_add(2)),
    );
    let (o10, o11, o12) = (
        usize::from(dot1),
        usize::from(dot1.wrapping_add(1)),
        usize::from(dot1.wrapping_add(2)),
    );
    let (o20, o21, o22) = (
        usize::from(dot2),
        usize::from(dot2.wrapping_add(1)),
        usize::from(dot2.wrapping_add(2)),
    );
    let (e0, e1, e2) = (
        usize::from(fdst1),
        usize::from(fdst1.wrapping_add(1)),
        usize::from(fdst1.wrapping_add(2)),
    );
    let (f0, f1, f2) = (
        usize::from(fdst2),
        usize::from(fdst2.wrapping_add(1)),
        usize::from(fdst2.wrapping_add(2)),
    );
    let sk = usize::from(s_reg);
    for q in 0..4 {
        if all_active || active.0[q].mask_any() {
            let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
            let (bx1, by1, bz1) =
                arg_dot3_quad4_dir::<true>(regs, dx, dy, dz, b0, b1, b2, o10, base, q);
            regs[o10].0[q] = bx1;
            regs[o11].0[q] = by1;
            regs[o12].0[q] = bz1;
            let sv1 = regs[sk].0[q];
            let p1x = dx.mul_sub(sv1, bx1);
            let p1y = dy.mul_sub(sv1, by1);
            let p1z = dz.mul_sub(sv1, bz1);
            regs[e0].0[q] = p1x;
            regs[e1].0[q] = p1y;
            regs[e2].0[q] = p1z;
            let (bx2, by2, bz2) =
                arg_dot3_quad4_dir::<true>(regs, p1x, p1y, p1z, b0, b1, b2, o20, base, q);
            regs[o20].0[q] = bx2;
            regs[o21].0[q] = by2;
            regs[o22].0[q] = bz2;
            let sv2 = regs[sk].0[q];
            let p2x = p1x.mul_sub(sv2, bx2);
            let p2y = p1y.mul_sub(sv2, by2);
            let p2z = p1z.mul_sub(sv2, bz2);
            regs[f0].0[q] = p2x;
            regs[f1].0[q] = p2y;
            regs[f2].0[q] = p2z;
        } else {
            let (dx, dy, dz) = (regs[d0].0[q], regs[d1].0[q], regs[d2].0[q]);
            let sv1 = regs[sk].0[q];
            let p1x = dx.mul_sub(sv1, regs[o10].0[q]);
            let p1y = dy.mul_sub(sv1, regs[o11].0[q]);
            let p1z = dz.mul_sub(sv1, regs[o12].0[q]);
            regs[e0].0[q] = p1x;
            regs[e1].0[q] = p1y;
            regs[e2].0[q] = p1z;
            let sv2 = regs[sk].0[q];
            let p2x = p1x.mul_sub(sv2, regs[o20].0[q]);
            let p2y = p1y.mul_sub(sv2, regs[o21].0[q]);
            let p2z = p1z.mul_sub(sv2, regs[o22].0[q]);
            regs[f0].0[q] = p2x;
            regs[f1].0[q] = p2y;
            regs[f2].0[q] = p2z;
        }
    }
}

/// The four-candidate `ArgDot3` scan plus the general form, outlined so `run` holds neither
/// unrolled scan and carries no three-lane live set across the dispatch table.
#[inline(never)]
fn exec_arg_dot3_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dst, dir, base) = (op.a(), op.b(), op.c());
    let disjoint = op.e() & 0x80 != 0;
    let cmp_byte = op.e() & 0x7F;
    if op.imm() == SELF_SEED_SCORE && cmp_byte == CmpOp::Gt as u8 && op.d() == 4 && disjoint {
        exec_arg_dot3_quads_fast(regs, active, all_active, dst, dir, base);
    } else {
        exec_arg_dot3_general(
            &mut regs[..],
            active,
            u16::from(dst),
            u16::from(dir),
            u16::from(base),
            op.imm(),
            op.d(),
            cmp_from(cmp_byte),
        );
    }
}

/// The four-candidate `ReduceDot3` scan plus the general form, split from `ArgDot3` so the tag
/// dispatch needs no branch inside the scan.
#[inline(never)]
fn exec_reduce_dot3_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let (dst, dir, base) = (op.a(), op.b(), op.c());
    let disjoint = op.e() & 0x80 != 0;
    let is_min = op.e() & 1 != 0;
    if op.d() == 4 && disjoint {
        if is_min {
            reduce_dot3_quads::<true>(regs, active, all_active, dst, dir, base);
        } else {
            reduce_dot3_quads::<false>(regs, active, all_active, dst, dir, base);
        }
    } else {
        exec_reduce_dot3(
            &mut regs[..],
            active,
            u16::from(dst),
            u16::from(dir),
            u16::from(base),
            op.d(),
            is_min,
        );
    }
}

/// `VecBinS` `x * s1` followed by `x - s2` or `s2 - x` over the same lane window: one helper
/// call keeps the intermediate product in a register instead of storing and reloading it.
#[inline(never)]
fn exec_vec_bin_s_mul_sub_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = (op.imm() & 0xFF) as u8;
    let rev = op.imm() & 0x100 != 0;
    let s1 = regs.rd(u16::from(op.c()));
    let s2 = regs.rd(u16::from(op.e()));
    let (src, dst1, dst2) = (op.rb(), op.ra(), op.rd());
    macro_rules! step {
        ($i:expr) => {{
            let t = regs.rd(src + $i).mul(s1);
            regs.wr(dst1 + $i, t);
            let v = if rev { s2.sub(t) } else { t.sub(s2) };
            regs.wr(dst2 + $i, v);
        }};
    }
    // Fusion only emits this op with `count <= 4`, so the four unrolled lanes cover every word.
    if count > 0 {
        let i = 0u16;
        step!(i);
    }
    if count > 1 {
        let i = 1u16;
        step!(i);
    }
    if count > 2 {
        let i = 2u16;
        step!(i);
    }
    if count > 3 {
        let i = 3u16;
        step!(i);
    }
}

/// `VecBinS` `x * s1` followed by `VecBinS` `Add` of `s2`: one helper call keeps the first
/// product in a register instead of storing and reloading it.
#[inline(never)]
fn exec_vec_bin_s_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = op.imm() as u8;
    let skip_dst1 = op.imm() & 0x100 != 0;
    let s1 = regs.rd(u16::from(op.c()));
    let s2 = regs.rd(u16::from(op.e()));
    let (src, dst1, dst2) = (op.rb(), op.ra(), op.rd());
    macro_rules! step {
        ($i:expr) => {{
            let t = regs.rd(src + $i).mul(s1);
            if !skip_dst1 {
                regs.wr(dst1 + $i, t);
            }
            regs.wr(dst2 + $i, t.add(s2));
        }};
    }
    if count > 0 {
        let i = 0u16;
        step!(i);
    }
    if count > 1 {
        let i = 1u16;
        step!(i);
    }
    if count > 2 {
        let i = 2u16;
        step!(i);
    }
    if count > 3 {
        let i = 3u16;
        step!(i);
    }
}

/// `VecBinS` `x * s1` followed by another `VecBinS` `Mul` of that result: one helper call keeps
/// the first product in a register instead of storing and reloading it.
#[inline(never)]
fn exec_vec_bin_s_mul_mul_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = op.imm() as u8;
    let s1 = regs.rd(u16::from(op.c()));
    let s2 = regs.rd(u16::from(op.e()));
    let (src, dst1, dst2) = (op.rb(), op.ra(), op.rd());
    macro_rules! step {
        ($i:expr) => {{
            let t = regs.rd(src + $i).mul(s1);
            regs.wr(dst1 + $i, t);
            regs.wr(dst2 + $i, t.mul(s2));
        }};
    }
    // Fusion only emits this op with `count <= 4`, so the four unrolled lanes cover every word.
    if count > 0 {
        let i = 0u16;
        step!(i);
    }
    if count > 1 {
        let i = 1u16;
        step!(i);
    }
    if count > 2 {
        let i = 2u16;
        step!(i);
    }
    if count > 3 {
        let i = 3u16;
        step!(i);
    }
}

/// `VecBin`: the vector-vector lane loop, split from `VecBinS` so each match arm keeps only
/// its own register pressure and the non-scalar loop stays compact.
#[inline(never)]
fn exec_vec_bin_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let count = op.rd();
    macro_rules! bin_loop {
        ($method:ident) => {
            unroll4!(
                count,
                |i| {
                    let b = regs.rd(op.rb() + i);
                    let c = regs.rd(op.rc() + i);
                    let v = b.$method(c);
                    regs.wr(op.ra() + i, v);
                },
                {}
            );
        };
    }
    macro_rules! bin_loop_rev {
        ($f:expr) => {
            unroll4!(
                count,
                |i| {
                    let l = regs.rd(op.rc() + i);
                    let r = regs.rd(op.rb() + i);
                    let v = $f(l, r);
                    regs.wr(op.ra() + i, v);
                },
                {}
            );
        };
    }
    match op.re() {
        x if x == VecBinOp::Add as u16 => {
            if count <= 4 {
                bin_loop!(add);
                return;
            }
        }
        x if x == VecBinOp::Sub as u16 => {
            if count <= 4 {
                bin_loop!(sub);
                return;
            }
        }
        x if x == VecBinOp::Mul as u16 => {
            if count <= 4 {
                bin_loop!(mul);
                return;
            }
        }
        x if x == VecBinOp::Div as u16 => {
            if count <= 4 {
                bin_loop!(div);
                return;
            }
        }
        x if x == VecBinOp::Min as u16 => {
            if count <= 4 {
                bin_loop!(min);
                return;
            }
        }
        x if x == VecBinOp::Max as u16 => {
            if count <= 4 {
                bin_loop!(max);
                return;
            }
        }
        x if x == VecBinOp::SubR as u16 => {
            if count <= 4 {
                bin_loop_rev!(|l: Lane16, r: Lane16| l.sub(r));
                return;
            }
        }
        x if x == VecBinOp::Step as u16 => {
            if count <= 4 {
                unroll4!(
                    count,
                    |i| {
                        let c = regs.rd(op.rc() + i);
                        let b = regs.rd(op.rb() + i);
                        let v = c.ge(b).and(Lane16::splat_f32(1.0));
                        regs.wr(op.ra() + i, v);
                    },
                    {}
                );
                return;
            }
        }
        x if x == VecBinOp::DivR as u16 || x == VecBinOp::StepR as u16 => {}
        _ => {
            // Unreachable for an encoded program; a future opcode keeps the wide body.
            exec_vec_op_slow(regs.as_mut_slice(), slow_ops, pc, active, all_active);
            return;
        }
    }
    exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
}

/// `VecBinS`: the scalar-vector lane loop, unrolled for counts up to four with the scalar
/// loaded once; other counts keep the wide body.
#[inline(never)]
fn exec_vec_bin_s_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let count = op.rd();
    macro_rules! bin_loop {
        ($method:ident) => {{
            let s = regs.rd(op.rc());
            unroll4!(
                count,
                |i| {
                    let v = regs.rd(op.rb() + i).$method(s);
                    regs.wr(op.ra() + i, v);
                },
                {}
            );
        }};
    }
    macro_rules! bin_loop_rev {
        ($f:expr) => {{
            let s = regs.rd(op.rc());
            unroll4!(
                count,
                |i| {
                    let v = $f(s, regs.rd(op.rb() + i));
                    regs.wr(op.ra() + i, v);
                },
                {}
            );
        }};
    }
    match op.re() {
        x if x == VecBinOp::Add as u16 => {
            if count <= 4 {
                bin_loop!(add);
                return;
            }
        }
        x if x == VecBinOp::Sub as u16 => {
            if count <= 4 {
                bin_loop!(sub);
                return;
            }
        }
        x if x == VecBinOp::Mul as u16 => {
            if count <= 4 {
                bin_loop!(mul);
                return;
            }
        }
        x if x == VecBinOp::Div as u16 => {
            if count <= 4 {
                bin_loop!(div);
                return;
            }
        }
        x if x == VecBinOp::Min as u16 => {
            if count <= 4 {
                bin_loop!(min);
                return;
            }
        }
        x if x == VecBinOp::Max as u16 => {
            if count <= 4 {
                bin_loop!(max);
                return;
            }
        }
        x if x == VecBinOp::SubR as u16 => {
            if count <= 4 {
                bin_loop_rev!(|l: Lane16, r: Lane16| l.sub(r));
                return;
            }
        }
        x if x == VecBinOp::Step as u16 => {
            if count <= 4 {
                let s = regs.rd(op.rc());
                unroll4!(
                    count,
                    |i| {
                        let v = s.ge(regs.rd(op.rb() + i)).and(Lane16::splat_f32(1.0));
                        regs.wr(op.ra() + i, v);
                    },
                    {}
                );
                return;
            }
        }
        x if x == VecBinOp::DivR as u16 || x == VecBinOp::StepR as u16 => {}
        _ => {
            // Unreachable for an encoded program; a future opcode keeps the wide body.
            exec_vec_op_slow(regs.as_mut_slice(), slow_ops, pc, active, all_active);
            return;
        }
    }
    exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
}

/// `VecUn`: the per-lane unary loops and per-quad transcendentals, outlined with `VecBin`.
#[inline(never)]
fn exec_vec_un_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    slow_ops: &[Op],
    pc: usize,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    macro_rules! un_loop {
        ($method:ident) => {{
            unroll4!(
                op.rd(),
                |i| {
                    let v = regs.rd(op.rb() + i).$method();
                    regs.wr(op.ra() + i, v);
                },
                {
                    exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
                }
            );
        }};
    }
    // The transcendentals run per live quad over the fixed file, so the op is matched
    // once and the register reads need no bounds checks.
    macro_rules! vec_un_math {
        ($op:ident) => {
            super::exec_vec_un_math(
                &mut regs,
                VecUnOp::$op,
                op.rd() as u8,
                op.ra(),
                op.rb(),
                active,
            )
        };
    }
    match op.re() {
        x if x == VecUnOp::Neg as u16 => un_loop!(neg),
        x if x == VecUnOp::Abs as u16 => un_loop!(abs),
        x if x == VecUnOp::Floor as u16 => un_loop!(floor),
        x if x == VecUnOp::Fract as u16 => un_loop!(fract),
        x if x == VecUnOp::Sqrt as u16 => un_loop!(sqrt),
        x if x == VecUnOp::Exp as u16 => vec_un_math!(Exp),
        x if x == VecUnOp::Exp2 as u16 => vec_un_math!(Exp2),
        x if x == VecUnOp::Sin as u16 => vec_un_math!(Sin),
        x if x == VecUnOp::Cos as u16 => vec_un_math!(Cos),
        _ => {
            // Unreachable for an encoded program; a future opcode keeps the wide body.
            exec_vec_op_slow(regs.as_mut_slice(), slow_ops, pc, active, all_active);
        }
    }
}

/// `Dot3` on the fixed register file: one quad at a time, storing between quads so no cross-quad
/// load hoisting can push all six operands' quads into one oversized live range.
#[inline(never)]
fn exec_dot3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let (a, b) = (op.b(), op.c());
    let (a0, a1, a2) = (
        usize::from(a),
        usize::from(a.wrapping_add(1)),
        usize::from(a.wrapping_add(2)),
    );
    let (b0, b1, b2) = (
        usize::from(b),
        usize::from(b.wrapping_add(1)),
        usize::from(b.wrapping_add(2)),
    );
    let dst = usize::from(op.a());
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            regs[dst].0[q] = dot3(
                regs[a0].0[q],
                regs[b0].0[q],
                regs[a1].0[q],
                regs[b1].0[q],
                regs[a2].0[q],
                regs[b2].0[q],
            );
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// `SqrtMulMulAdd`: the square-root and multiply-add intermediates stay in registers.
#[inline(never)]
fn exec_sqrt_mul_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let t = regs[usize::from(op.b())].mul(regs[usize::from(op.c())]);
    let b = u16::from(op.imm() as u8);
    let v = regs[usize::from(op.e())].mul_add(regs[usize::from(b)], t);
    regs[usize::from(op.d())] = v;
    regs[usize::from(op.a())] = v.sqrt();
}

/// `MulMulAddExitVecBin2`: the squared components, dot product and updated pair stay in
/// registers, returning target, `sp` and `all_active` packed like `exec_sub_mul_masked_add_chain`.
#[inline(never)]
fn exec_mul_mul_add_exit_vec_bin2(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
) -> u64 {
    let sq = regs[usize::from(op.b())];
    let t = sq.mul(sq);
    regs[usize::from(op.a())] = t;
    let ds = regs[usize::from(op.b().wrapping_add(1))];
    let dot = ds.mul_add(ds, t);
    let leaving = masks
        .active
        .and(cmp_mask_byte(op.e(), dot, regs[usize::from(op.c())]));
    let still = regs[usize::from(op.d())].andnot(leaving);
    regs[usize::from(op.d())] = still;
    let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
    let next_active = activate(next, masks.retired, all_alive);
    let mut sp = sp;
    push_depth(&mut sp);
    st_set(&mut masks.stack, sp, next);
    let any = next_active.mask_any();
    let all_active = any && next_active.mask_all();
    masks.active = next_active;
    let ra_next = usize::from(op.a().wrapping_add(1));
    let mut target = u32::MAX;
    if !any {
        regs[ra_next] = dot;
        target = u32::from(op.imm());
    } else {
        regs[ra_next] = ds.mul(ds);
    }
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// Three scalar `Mul`s where the second uses the first result and the third squares the second:
/// each intermediate stays in a register and only the surviving destinations are stored.
#[inline(never)]
fn exec_mul_chain3(regs: &mut [Lane16; FAST_REG_CAP], op1: FastOp, op2: FastOp, op3: FastOp) {
    let (a1, b1, c1) = (op1.a(), op1.b(), op1.c());
    let (a2, b2, c2) = (op2.a(), op2.b(), op2.c());
    let a3 = op3.a();
    let v1 = {
        let b = regs[usize::from(b1)];
        let c = if c1 == b1 { b } else { regs[usize::from(c1)] };
        b.mul(c)
    };
    if a1 != a2 && a1 != a3 {
        regs[usize::from(a1)] = v1;
    }
    let b = if b2 == a1 { v1 } else { regs[usize::from(b2)] };
    let c = if c2 == b2 {
        b
    } else if c2 == a1 {
        v1
    } else {
        regs[usize::from(c2)]
    };
    let v2 = b.mul(c);
    if a2 != a3 {
        regs[usize::from(a2)] = v2;
    }
    regs[usize::from(a3)] = v2.mul(v2);
}

/// Two-lane vector subtract plus the scalar third component and `Norm3`: the differences stay
/// in locals for the normalization, and the intermediate vector registers are still written.
#[inline(never)]
fn exec_vec3_sub_norm3(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let base = op.b();
    let src1 = op.c();
    let src2 = op.d();
    let sub_a = op.e();
    let sub_b = op.imm() as u8;
    let is_s = op.imm() & 0x100 != 0;
    let z = regs[usize::from(sub_a)].sub(regs[usize::from(sub_b)]);
    regs[usize::from(base.wrapping_add(2))] = z;
    let s1 = usize::from(src1);
    let s2 = usize::from(src2);
    let (x0, x1) = if is_s {
        let s = regs[s2];
        (s.sub(regs[s1]), s.sub(regs[s1.wrapping_add(1)]))
    } else {
        (
            regs[s1].sub(regs[s2]),
            regs[s1.wrapping_add(1)].sub(regs[s2.wrapping_add(1)]),
        )
    };
    regs[usize::from(base)] = x0;
    regs[usize::from(base.wrapping_add(1))] = x1;
    let dst = op.a();
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    let zreg = usize::from(base.wrapping_add(2));
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let (x, y, zz) = (x0.0[q], x1.0[q], regs[zreg].0[q]);
            let d = x.mul(x).add(y.mul(y)).add(zz.mul(zz));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs[o0].0[q] = x.mul(inv);
            regs[o1].0[q] = y.mul(inv);
            regs[o2].0[q] = zz.mul(inv);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// Three chained `SubMulAddFast` bilinear-mix steps: the shared temporary subtract and the two
/// intermediate mixes stay in registers, and the second/third op words supply their operands.
#[inline(never)]
fn exec_sub_mul_add_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
) {
    let (a0, b0, c0, d0, e0) = (op1.a(), op1.b(), op1.c(), op1.d(), op1.e());
    let (a1, b1, c1, d1, e1) = (op2.a(), op2.b(), op2.c(), op2.d(), op2.e());
    let (a2, b2, c2, d2, e2) = (op3.a(), op3.b(), op3.c(), op3.d(), op3.e());
    let t1 = regs[usize::from(b0)].sub(regs[usize::from(c0)]);
    let v1 = t1.mul_add(regs[usize::from(e0)], regs[usize::from(c0)]);
    let t2 = regs[usize::from(b1)].sub(regs[usize::from(c1)]);
    let v2 = t2.mul_add(regs[usize::from(e1)], regs[usize::from(c1)]);
    let pick = |r: u8, regs: &[Lane16; FAST_REG_CAP]| -> Lane16 {
        if r == d1 {
            v2
        } else if r == a1 {
            t2
        } else if r == d0 {
            v1
        } else if r == a0 {
            t1
        } else {
            regs[usize::from(r)]
        }
    };
    let b = pick(b2, regs);
    let c = pick(c2, regs);
    let e = pick(e2, regs);
    let t3 = b.sub(c);
    let v3 = t3.mul_add(e, c);
    let store_a0 = a0 != d0 && a0 != a1 && a0 != d1 && a0 != a2 && a0 != d2;
    let store_d0 = d0 != a1 && d0 != d1 && d0 != a2 && d0 != d2;
    let store_a1 = a1 != d1 && a1 != a2 && a1 != d2;
    let store_d1 = d1 != a2 && d1 != d2;
    let store_a2 = a2 != d2;
    if store_a0 {
        regs[usize::from(a0)] = t1;
    }
    if store_d0 {
        regs[usize::from(d0)] = v1;
    }
    if store_a1 {
        regs[usize::from(a1)] = t2;
    }
    if store_d1 {
        regs[usize::from(d1)] = v2;
    }
    if store_a2 {
        regs[usize::from(a2)] = t3;
    }
    regs[usize::from(d2)] = v3;
}

/// `VecBin Mul` square, `VecBinSMulSub` smooth term and `VecBin Mul` result over the same
/// register window: the square and subtract result stay in locals instead of round-tripping.
#[inline(never)]
fn exec_vec_bin_smooth_u_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
) {
    let mut regs = FastRegs(regs);
    let count = op1.d();
    let src = u16::from(op1.b());
    let dst_f2 = u16::from(op1.a());
    let dst_t = u16::from(op2.a());
    let dst_v = u16::from(op2.d());
    let dst_u = u16::from(op3.a());
    let s1 = regs.rd(u16::from(op2.c()));
    let s2 = regs.rd(u16::from(op2.e()));
    let rev = op2.imm() & 0x100 != 0;
    let write_f2 = dst_f2 != dst_u;
    let write_t = dst_t != dst_v && dst_t != dst_u;
    let write_v = dst_v != dst_u;
    macro_rules! step {
        ($i:expr) => {{
            let i = $i;
            let f = regs.rd(src + i);
            let f2 = f.mul(f);
            if write_f2 {
                regs.wr(dst_f2 + i, f2);
            }
            let t = f.mul(s1);
            if write_t {
                regs.wr(dst_t + i, t);
            }
            let v = if rev { s2.sub(t) } else { t.sub(s2) };
            if write_v {
                regs.wr(dst_v + i, v);
            }
            regs.wr(dst_u + i, f2.mul(v));
        }};
    }
    // Fusion only emits counts 1..=4.
    if count > 0 {
        let i = 0u16;
        step!(i);
    }
    if count > 1 {
        let i = 1u16;
        step!(i);
    }
    if count > 2 {
        let i = 2u16;
        step!(i);
    }
    if count > 3 {
        let i = 3u16;
        step!(i);
    }
}

/// The Mandelbrot inner-loop chain: `MulMulAddExitVecBin2`, `SubMul` and
/// `MaskedAddMaskedMulAdd` share the squared components, dot product and updated pair in locals.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_sub_mul_masked_add_chain(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op1: FastOp,
    op2: FastOp,
    op3: FastOp,
    sp: usize,
    all_alive: bool,
) -> u64 {
    let (ra7, rb7, rc7, rd7) = (op1.a(), op1.b(), op1.c(), op1.d());
    let sq = regs[usize::from(rb7)];
    let t = sq.mul(sq);
    let ds = regs[usize::from(rb7.wrapping_add(1))];
    let dot = ds.mul_add(ds, t);
    let leaving = masks
        .active
        .and(cmp_mask_byte(op1.e(), dot, regs[usize::from(rc7)]));
    let still = regs[usize::from(rd7)].andnot(leaving);
    regs[usize::from(rd7)] = still;
    let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
    let next_active = activate(next, masks.retired, all_alive);
    let mut sp = sp;
    push_depth(&mut sp);
    st_set(&mut masks.stack, sp, next);
    let any = next_active.mask_any();
    let all_active = any && next_active.mask_all();
    masks.active = next_active;
    let ra7_next = usize::from(ra7.wrapping_add(1));
    let rb7n = rb7.wrapping_add(1);
    let ds_slot = usize::from(rb7n);
    let mut target = u32::MAX;
    if !any {
        let ds = regs[ds_slot];
        let dot = ds.mul_add(ds, t);
        regs[usize::from(ra7)] = t;
        regs[ra7_next] = dot;
        target = u32::from(op1.imm());
    } else {
        let sq = regs[usize::from(rb7)];
        let ds = regs[ds_slot];
        let ds2 = ds.mul(ds);
        regs[ra7_next] = ds2;
        let (ra8, re8) = (op2.a(), op2.e());
        let t8 = t.sub(ds2);
        regs[usize::from(ra8)] = t8;
        let v8 = regs[usize::from(re8)].mul(sq);
        regs[usize::from(op2.d())] = v8;
        let ma_dst = usize::from(op3.a());
        let v = t8.add(regs[usize::from(op3.c())]);
        let out = if all_active {
            v
        } else {
            Lane16::select(next_active, v, sq)
        };
        regs[ma_dst] = out;
        let hi = usize::from((op3.imm() >> 8) as u8);
        let v2 = v8.mul_add(ds, regs[hi]);
        let mm_dst = usize::from(op3.d());
        let out2 = if all_active {
            v2
        } else {
            Lane16::select(next_active, v2, ds)
        };
        regs[mm_dst] = out2;
    }
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// `MaskedMov`/`MaskedSub`/`MaskedMul`/`MaskedMulAdd`/`MaskedClearIf` and `Step`, outlined so the
/// hot dispatch loop carries no masked read-modify-write body or extra live lanes.
#[inline(never)]
fn exec_masked_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    all_active: bool,
    op: FastOp,
) {
    let mut regs = FastRegs(regs);
    match op.tag() {
        Tag::Step => {
            let v = regs
                .rd(op.rc())
                .ge(regs.rd(op.rb()))
                .and(Lane16::splat_f32(1.0));
            regs.wr(op.ra(), v);
        }
        Tag::MaskedMov => {
            let v = regs.rd(op.rb());
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMov2 => {
            let v1 = regs.rd(op.rb());
            let v2 = regs.rd(op.rd());
            let old1 = regs.rd(op.ra());
            let old2 = regs.rd(op.rc());
            let o1 = if all_active {
                v1
            } else {
                Lane16::select(*active, v1, old1)
            };
            let o2 = if all_active {
                v2
            } else {
                Lane16::select(*active, v2, old2)
            };
            regs.wr(op.ra(), o1);
            regs.wr(op.rc(), o2);
        }
        Tag::MaskedSub => {
            let v = regs.rd(op.rb()).sub(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMul => {
            let v = regs.rd(op.rb()).mul(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedMulAdd => {
            let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(*active, v, old)
                },
            );
        }
        Tag::MaskedClearIf => {
            let mask = (*active).and(mask_from_nonzero(regs.rd(op.rb())));
            let old = regs.rd(op.ra());
            regs.wr(op.ra(), old.andnot(mask));
        }
        _ => {}
    }
}

/// `DfDx`, `DfDy` and `Fwidth`, including the fused `Fwidth`+`Max`: one derivative op on the
/// fixed register file, outlined so `run` carries no derivative body or `deriv_scale` constant.
/// The scale crosses the ABI as bits so LLVM's argument promotion keeps it in a GPR instead of
/// an XMM register that `run` would spill across calls.
#[inline(never)]
fn exec_deriv_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp, deriv_scale_bits: u32) {
    let src = regs[usize::from(op.b())];
    let v = match op.c() {
        0 => src.dfdx(),
        1 => src.dfdy(),
        _ => src.fwidth(),
    };
    let d = scale_deriv(v, f32::from_bits(deriv_scale_bits));
    regs[usize::from(op.a())] = d;
    if op.imm() != 0 {
        let other = regs[usize::from(op.e())];
        regs[usize::from(op.d())] = d.max(other);
    }
}

/// `Abs`, outlined so `run` carries no `abs` mask constant across its dispatch table.
#[inline(never)]
fn exec_abs_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let v = regs[usize::from(op.b())].abs();
    regs[usize::from(op.a())] = v;
}

/// `Fract`, outlined so `run` carries no fract-cap constant across its dispatch table.
#[inline(never)]
fn exec_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let v = regs[usize::from(op.b())].fract();
    regs[usize::from(op.a())] = v;
}

/// `Smoothstep` for the one-register form (`count == 1`) the optimizer emits: four quads of
/// `t = clamp((x - e0) * inv, 0, 1)` and `t * t * (3 - 2 * t)`, bit-identical to
/// `smoothstep_one`. Per-quad loads and stores keep no vector live across the quad loop.
#[inline(always)]
fn smoothstep_fixed_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let (dst_i, x_i, e0_i, e1_i) = (
        usize::from(op.a()),
        usize::from(op.b()),
        usize::from(op.c()),
        usize::from(op.d()),
    );
    let precomputed = op.imm() as u8 & 0b1000 != 0;
    let zero = Lane4::splat_f32(0.0);
    let one = Lane4::splat_f32(1.0);
    let two = Lane4::splat_f32(2.0);
    let three = Lane4::splat_f32(3.0);
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let num = regs[x_i].0[q].sub(regs[e0_i].0[q]);
            let raw = if precomputed {
                num.mul(regs[e1_i].0[q])
            } else {
                num.div(regs[e1_i].0[q].sub(regs[e0_i].0[q]))
            };
            let t = raw.max(zero).min(one);
            regs[dst_i].0[q] = t.mul(t).mul(three.sub(two.mul(t)));
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// `Cross3`, `Reflect3` and `Smoothstep`: the three-lane vector ops, outlined so `run` carries
/// no three-register live set across the dispatch loop.
#[inline(never)]
fn exec_vec3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    match op.tag() {
        Tag::Cross3 => {
            let (a, b) = (op.b(), op.c());
            cross3_lanes(&mut regs[..], op.ra(), u16::from(a), u16::from(b));
        }
        Tag::Reflect3 => {
            let (i, n) = (op.b(), op.c());
            reflect3_lanes(&mut regs[..], op.ra(), u16::from(i), u16::from(n));
        }
        Tag::Smoothstep => {
            if op.e() == 1 {
                smoothstep_fixed_fast(regs, op);
                return;
            }
            let (x, e0, e1) = (op.b(), op.c(), op.d());
            smoothstep_lanes(
                &mut regs[..],
                op.ra(),
                u16::from(x),
                u16::from(e0),
                u16::from(e1),
                op.e(),
                op.imm() as u8,
            );
        }
        _ => {}
    }
}

/// `Norm3`: three lane registers normalized one quad at a time, outlined so `run` keeps its
/// XMM registers free for the scalar ALU loop.
#[inline(never)]
fn exec_norm3_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let src = op.b();
    let dst = op.a();
    let (s0, s1, s2) = (
        usize::from(src),
        usize::from(src.wrapping_add(1)),
        usize::from(src.wrapping_add(2)),
    );
    let (o0, o1, o2) = (
        usize::from(dst),
        usize::from(dst.wrapping_add(1)),
        usize::from(dst.wrapping_add(2)),
    );
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let (x, y, z) = (regs[s0].0[q], regs[s1].0[q], regs[s2].0[q]);
            let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs[o0].0[q] = x.mul(inv);
            regs[o1].0[q] = y.mul(inv);
            regs[o2].0[q] = z.mul(inv);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// Three-lane `VecBin` add/sub followed by `Norm3`: the intermediate vector stays in locals for
/// the normalization while the `VecBin` destination is still written for later readers.
#[inline(never)]
fn exec_vec_bin_norm3(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let dst_norm = u16::from(op.a());
    let dst_vec = u16::from(op.b());
    let src_a = u16::from(op.c());
    let src_b = u16::from(op.d());
    let is_add = op.e() == VecBinOp::Add as u8;
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let qb = q as u8;
            let (a0, a1, a2) = (
                regs.get_q4(src_a, qb),
                regs.get_q4(src_a + 1, qb),
                regs.get_q4(src_a + 2, qb),
            );
            let (b0, b1, b2) = (
                regs.get_q4(src_b, qb),
                regs.get_q4(src_b + 1, qb),
                regs.get_q4(src_b + 2, qb),
            );
            let (x, y, z) = if is_add {
                (a0.add(b0), a1.add(b1), a2.add(b2))
            } else {
                (a0.sub(b0), a1.sub(b1), a2.sub(b2))
            };
            regs.set_q4(dst_vec, qb, x);
            regs.set_q4(dst_vec + 1, qb, y);
            regs.set_q4(dst_vec + 2, qb, z);
            let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
            let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
            regs.set_q4(dst_norm, qb, x.mul(inv));
            regs.set_q4(dst_norm + 1, qb, y.mul(inv));
            regs.set_q4(dst_norm + 2, qb, z.mul(inv));
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// `Dot3` followed by `Max` of its result: the dot stays in a register for the clamp while its
/// destination is still written for later readers.
#[inline(never)]
fn exec_dot3_max(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let dst_max = u16::from(op.a());
    let dst_dot = u16::from(op.b());
    let src_a = u16::from(op.c());
    let src_b = u16::from(op.d());
    let other_reg = u16::from(op.e());
    let dot_is_left = op.imm() & 1 != 0;
    macro_rules! quad {
        ($q:expr) => {{
            let q = $q;
            let qb = q as u8;
            let dot = dot3(
                regs.get_q4(src_a, qb),
                regs.get_q4(src_b, qb),
                regs.get_q4(src_a + 1, qb),
                regs.get_q4(src_b + 1, qb),
                regs.get_q4(src_a + 2, qb),
                regs.get_q4(src_b + 2, qb),
            );
            regs.set_q4(dst_dot, qb, dot);
            let other = if other_reg == dst_dot {
                dot
            } else {
                regs.get_q4(other_reg, qb)
            };
            let v = if dot_is_left {
                dot.max(other)
            } else {
                other.max(dot)
            };
            regs.set_q4(dst_max, qb, v);
        }};
    }
    quad!(0);
    quad!(1);
    quad!(2);
    quad!(3);
}

/// The wide vector body for a `VecBin`/`VecUn` opcode with no inline packed arm: unreachable for
/// an encoded program, kept for a future opcode. Both packed arms call this, so `wasm-opt -O3`
/// keeps it outlined and `run` carries no five-argument wide-vector call.
#[inline(never)]
fn exec_vec_op_slow(
    regs: &mut [Lane16],
    slow_ops: &[Op],
    pc: usize,
    active: &Lane16,
    all_active: bool,
) {
    if let Some(&original) = slow_ops.get(pc) {
        exec_vec_op(regs, original, active, all_active);
    }
}

/// Lane state an exit hands back to the hot loop; the new active mask is written in place.
struct ExitState {
    all_alive: bool,
    all_active: bool,
    stop: bool,
}

/// `discard` and the divergent `return vec4`. The first exit of a run is also where
/// `retired`/`discarded` are initialized, so the hot loop's prologue stores neither.
#[inline(never)]
fn exec_exit_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if all_alive {
        masks.retired = Lane16::zero();
        masks.discarded = Lane16::zero();
    }
    let (state, stop) = if op.tag() == Tag::Discard {
        exec_discard(
            &mut masks.stack,
            sp,
            masks.retired,
            masks.discarded,
            masks.active,
        )
    } else {
        exec_divergent_return(
            &regs[..],
            &masks.stack,
            sp,
            outs,
            op.ra(),
            masks.retired,
            masks.discarded,
            masks.active,
            all_alive,
            all_active,
        )
    };
    masks.retired = state.retired;
    masks.discarded = state.discarded;
    masks.active = state.active;
    ExitState {
        all_alive: state.all_alive,
        all_active: state.all_active,
        stop,
    }
}

/// `return vec4` slow path: masked fragment merge/exit and the vertex output copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_return_vec4_slow(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if op.tag() == Tag::VecLoadInputReturnVec4 {
        return exec_vec_load_return_fast(regs, ctx, outs, masks, op, sp, all_alive, all_active);
    }
    let fragment = ctx.fragment;
    let src = op.ra();
    let still_live = if all_alive {
        masks.active
    } else {
        masks.retired.or(masks.active)
    };
    if fragment && sp == 0 && still_live.mask_all() {
        merge_frag_return(outs, &regs[..], src, &masks.active);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    if fragment {
        return exec_exit_fast(regs, outs, masks, op, sp, all_alive, all_active);
    }
    if let Some(v_out) = outs.vert.as_mut() {
        for (c, slot) in v_out.iter_mut().take(4).enumerate() {
            *slot = regs[usize::from((src + c as u16) as u8)];
        }
    }
    ExitState {
        all_alive,
        all_active,
        stop: true,
    }
}

/// `LoopPush`, `MaskElse` and `ExitIf`: the rare block entry/else/exit ops, which share the wide
/// interpreter's `exec_loop_ctl`. Returns target, sp and all_active packed in one `u64` so `run`
/// needs no address-taken flow locals; `u32::MAX` means the block did not branch.
#[inline(never)]
fn exec_loop_ctl_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut regs = FastRegs(regs);
    let mut sp = sp;
    let mut all_active = all_active;
    // Inlined `LoopPush`/`MaskElse`/`ExitIf` bodies: constructing an `Op` for the shared
    // `exec_loop_ctl` would need a 48-byte shadow frame.
    let target = match op.tag() {
        Tag::MaskElseAdd => {
            let target = if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(u32::from(op.imm()))
                }
            } else {
                None
            };
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.ra()))
                };
                regs.wr(op.ra(), out);
            }
            target
        }
        Tag::LoopPush => {
            let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(u32::from(op.imm()))
            } else {
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Tag::MaskElse => {
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(u32::from(op.imm()))
                }
            } else {
                None
            }
        }
        Tag::ExitIf => {
            let leaving = masks.active.and(mask_from_nonzero(regs.rd(op.ra())));
            let still = regs.rd(op.rb()).andnot(leaving);
            regs.wr(op.rb(), still);
            let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(u32::from(op.imm()))
            }
        }
        Tag::MaskPopMaskedAddLoopEnd => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            }
            let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
            let out = if all_active {
                v
            } else {
                Lane16::select(masks.active, v, regs.rd(op.ra()))
            };
            regs.wr(op.ra(), out);
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            }
            Some(u32::from(op.imm()))
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// `VecFmaddS` followed by `VecUn Floor` and `VecUn Fract` over the same destination. Each pass
/// covers all lanes before the next starts, preserving the sequential op order on overlapping
/// register ranges.
#[inline(never)]
fn exec_vec_fmadd_floor_fract_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = (op.imm() >> 8) as u8;
    let s = regs.rd(op.rc());
    let fdst = u16::from(op.e());
    let frdst = u16::from(op.imm() as u8);
    unroll4!(
        count,
        |i| {
            let v = regs.rd(op.rb() + i).mul_add(s, regs.rd(op.rd() + i));
            regs.wr(op.ra() + i, v);
        },
        {
            for i in 0..count {
                let v = regs
                    .rd(op.rb() + u16::from(i))
                    .mul_add(s, regs.rd(op.rd() + u16::from(i)));
                regs.wr(op.ra() + u16::from(i), v);
            }
        }
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(op.ra() + i).floor();
            regs.wr(fdst + i, v);
        },
        {
            for i in 0..count {
                let v = regs.rd(op.ra() + u16::from(i)).floor();
                regs.wr(fdst + u16::from(i), v);
            }
        }
    );
    unroll4!(
        count,
        |i| {
            let v = regs.rd(op.ra() + i).fract();
            regs.wr(frdst + i, v);
        },
        {
            for i in 0..count {
                let v = regs.rd(op.ra() + u16::from(i)).fract();
                regs.wr(frdst + u16::from(i), v);
            }
        }
    );
}

/// Interleaved `VecFmaddFloorFract` for register windows that pass the fusion safety check:
/// one lane computes fmadd, floor and fract while its value is still in a register.
#[inline(always)]
fn exec_vec_fmadd_floor_fract_interleaved(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let count = ((op.imm() >> 8) & 0x7F) as u8;
    let s = regs.rd(op.rc());
    let fdst = u16::from(op.e());
    let frdst = u16::from(op.imm() as u8);
    unroll4!(
        count,
        |i| {
            let v = regs.rd(op.rb() + i).mul_add(s, regs.rd(op.rd() + i));
            regs.wr(op.ra() + i, v);
            regs.wr(fdst + i, v.floor());
            regs.wr(frdst + i, v.fract());
        },
        {}
    );
}

/// `VecFmadd` direct path: the same unrolled lane body `run` used to hold, kept outlined so
/// `run` stays compact and its `exec_cold_fast` call site keeps it from inlining.
#[inline(never)]
fn exec_vec_fmadd_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    unroll4!(
        op.re(),
        |i| {
            let v = regs
                .rd(op.rb() + i)
                .mul_add(regs.rd(op.rc() + i), regs.rd(op.rd() + i));
            regs.wr(op.ra() + i, v);
        },
        {
            exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
        }
    );
}

#[inline(never)]
fn exec_vec_fmsub_s_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let s = regs.rd(op.rc());
    unroll4!(
        op.re(),
        |i| {
            let v = regs.rd(op.rb() + i).mul_sub(s, regs.rd(op.rd() + i));
            regs.wr(op.ra() + i, v);
        },
        {
            exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
        }
    );
}

#[inline(never)]
fn exec_vec_select_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let cond = mask_from_nonzero(regs.rd(op.rb()));
    unroll4!(
        op.re(),
        |i| {
            let v = Lane16::select(cond, regs.rd(op.rc() + i), regs.rd(op.rd() + i));
            regs.wr(op.ra() + i, v);
        },
        {
            exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
        }
    );
}

#[inline(never)]
fn exec_vec_clamp_s_cold(
    regs: &mut [Lane16; FAST_REG_CAP],
    active: &Lane16,
    op: FastOp,
    all_active: bool,
) {
    let mut regs = FastRegs(regs);
    let (lo, hi) = (regs.rd(op.rc()), regs.rd(op.rd()));
    unroll4!(
        op.re(),
        |i| {
            let v = regs.rd(op.rb() + i).max(lo).min(hi);
            regs.wr(op.ra() + i, v);
        },
        {
            exec_vec_op_fast(regs.as_mut_slice(), active, op, all_active);
        }
    );
}

/// The aliasing `SubMulAdd` form, rare because the fast pair fusion claims the common shape.
#[inline(never)]
fn exec_sub_mul_add_cold(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let b = regs.rd(op.rb());
    let c = if op.rc() == op.rb() {
        b
    } else {
        regs.rd(op.rc())
    };
    let t = b.sub(c);
    regs.wr(op.ra(), t);
    let lo = u16::from(op.imm() as u8);
    let hi = u16::from((op.imm() >> 8) as u8);
    let e = if op.re() == op.ra() {
        t
    } else if op.re() == op.rb() {
        b
    } else if op.re() == op.rc() {
        c
    } else {
        regs.rd(op.re())
    };
    let l = if lo == op.re() {
        e
    } else if lo == op.ra() {
        t
    } else if lo == op.rb() {
        b
    } else if lo == op.rc() {
        c
    } else {
        regs.rd(lo)
    };
    let h = if hi == op.re() {
        e
    } else if hi == lo {
        l
    } else if hi == op.ra() {
        t
    } else if hi == op.rb() {
        b
    } else if hi == op.rc() {
        c
    } else {
        regs.rd(hi)
    };
    let v = e.mul_add(l, h);
    regs.wr(op.rd(), v);
}

/// `MulAdd` followed by a second `MulAdd` reading the first result: two fused products kept in
/// registers. Outlined so `run` stays compact; the `exec_cold_fast` call site keeps it outlined.
#[inline(never)]
fn exec_mul_add_mul_add_fast(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    let t = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
    regs.wr(op.ra(), t);
    let lo = u16::from(op.imm() as u8);
    let hi = u16::from((op.imm() >> 8) as u8);
    let v = regs.rd(lo).mul_add(regs.rd(hi), t);
    regs.wr(op.re(), v);
}

/// Fused `MulAddUnaryMulFract`-style non-hot math pairs kept out of the dispatch loop.
#[inline(never)]
fn exec_cold_math_pair(regs: &mut [Lane16; FAST_REG_CAP], op: FastOp) {
    let mut regs = FastRegs(regs);
    match op.tag() {
        Tag::MulMax => {
            let t = regs.rd(op.rb()).mul(regs.rd(op.rc()));
            regs.wr(op.ra(), t);
            let lo = u16::from(op.imm() as u8);
            let v = regs.rd(op.re()).max(regs.rd(lo));
            regs.wr(op.rd(), v);
        }
        Tag::SubMax | Tag::SubMin => {
            let t = regs.rd(op.rb()).sub(regs.rd(op.rc()));
            regs.wr(op.ra(), t);
            let other = regs.rd(op.re());
            let v = match (op.tag() == Tag::SubMin, op.imm() & 1 == 0) {
                (false, true) => t.max(other),
                (false, false) => other.max(t),
                (true, true) => t.min(other),
                (true, false) => other.min(t),
            };
            regs.wr(op.rd(), v);
        }
        Tag::DivLt | Tag::MaxMin => {
            let lo = u16::from(op.imm() as u8);
            let t = if op.tag() == Tag::MaxMin {
                regs.rd(op.rb()).max(regs.rd(op.rc()))
            } else {
                regs.rd(op.rb()).div(regs.rd(op.rc()))
            };
            regs.wr(op.ra(), t);
            let v = if op.tag() == Tag::MaxMin {
                regs.rd(op.re()).min(regs.rd(lo))
            } else {
                regs.rd(op.re()).lt(regs.rd(lo))
            };
            regs.wr(op.rd(), v);
        }
        _ => {}
    }
}

/// Rare mask-stack control ops behind one outlined dispatcher. Returns target, `sp`, `all_active`
/// and a back-jump flag packed into one `u64`; `u32::MAX` means the block did not branch.
#[inline(never)]
fn exec_rare_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    masks: &mut LaneMasks,
    op: FastOp,
    sp: usize,
    all_alive: bool,
    all_active: bool,
    fast_ops: &[FastOp],
    pc: usize,
) -> u64 {
    if op.tag() == Tag::SubMulMaskedAddChain {
        let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
        let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
        return exec_sub_mul_masked_add_chain(regs, masks, op, op2, op3, sp, all_alive);
    }
    let mut regs = FastRegs(regs);
    let mut sp = sp;
    let mut all_active = all_active;
    let mut back = 0u64;
    let target = match op.tag() {
        Tag::MaskElseAdd => {
            let mut target = None;
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    target = Some(u32::from(op.imm()));
                }
            }
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let old = regs.rd(op.ra());
                regs.wr(
                    op.ra(),
                    if all_active {
                        v
                    } else {
                        Lane16::select(masks.active, v, old)
                    },
                );
            }
            target
        }
        Tag::MaskElseAddPop => {
            let mut target = None;
            if sp > 0 {
                let flipped = st(&masks.stack, sp - 1).andnot(st(&masks.stack, sp));
                st_set(&mut masks.stack, sp, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    target = Some(u32::from(op.imm()));
                }
            }
            if target.is_none() {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let old = regs.rd(op.ra());
                regs.wr(
                    op.ra(),
                    if all_active {
                        v
                    } else {
                        Lane16::select(masks.active, v, old)
                    },
                );
            }
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
                all_active = masks.active.mask_all();
            }
            target
        }
        Tag::MaskPopMaskedAdd => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
                all_active = masks.active.mask_all();
            }
            let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
            let old = regs.rd(op.ra());
            regs.wr(
                op.ra(),
                if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, old)
                },
            );
            None
        }
        Tag::MaskPopIfCmp => {
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = if all_alive {
                    parent
                } else {
                    parent.andnot(masks.retired)
                };
            }
            let next =
                st(&masks.stack, sp).and(cmp_mask_byte(op.c(), regs.rd(op.ra()), regs.rd(op.rb())));
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                None
            }
        }
        Tag::MaskPushMov | Tag::MaskPushMov2 => {
            let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                let v1 = regs.rd(op.rc());
                let old1 = regs.rd(op.rb());
                let o1 = if all_active {
                    v1
                } else {
                    Lane16::select(masks.active, v1, old1)
                };
                regs.wr(op.rb(), o1);
                if op.tag() == Tag::MaskPushMov2 {
                    let v2 = regs.rd(op.re());
                    let old2 = regs.rd(op.rd());
                    let o2 = if all_active {
                        v2
                    } else {
                        Lane16::select(masks.active, v2, old2)
                    };
                    regs.wr(op.rd(), o2);
                }
                None
            }
        }
        Tag::MaskedAddMaskPopMaskedAddLoopEnd => {
            let inc = regs.rd(op.rc());
            let first = regs.rd(op.ra());
            let v1 = first.add(inc);
            let out1 = if all_active {
                v1
            } else {
                Lane16::select(masks.active, v1, first)
            };
            regs.wr(op.ra(), out1);
            let popped = sp > 0;
            let (active1, all1) = if popped {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                let active1 = activate(parent, masks.retired, all_alive);
                let all1 = active1.mask_all();
                (active1, all1)
            } else {
                (masks.active, all_active)
            };
            let second = regs.rd(op.rb());
            let v2 = second.add(inc);
            let out2 = if all1 {
                v2
            } else {
                Lane16::select(active1, v2, second)
            };
            regs.wr(op.rb(), out2);
            if sp > 0 {
                sp -= 1;
                let parent = st(&masks.stack, sp);
                masks.active = activate(parent, masks.retired, all_alive);
                all_active = masks.active.mask_all();
            } else if popped {
                masks.active = active1;
                all_active = all1;
            }
            back = 1;
            Some(u32::from(op.imm()))
        }
        Tag::EndIfExit | Tag::EndIfExitMul => {
            let still = regs.rd(op.ra()).andnot(masks.active);
            regs.wr(op.ra(), still);
            let parent = st(&masks.stack, sp.saturating_sub(1));
            let next = parent.and(mask_from_nonzero(still));
            st_set(&mut masks.stack, sp, next);
            masks.active = if all_alive {
                next
            } else {
                next.andnot(masks.retired)
            };
            let any = masks.active.mask_any();
            all_active = any && masks.active.mask_all();
            if !any {
                Some(u32::from(op.imm()))
            } else {
                if op.tag() == Tag::EndIfExitMul {
                    let v = regs.rd(op.rc()).mul(regs.rd(op.rd()));
                    regs.wr(op.rb(), v);
                }
                None
            }
        }
        Tag::ExitIfCmp => {
            let leaving =
                masks
                    .active
                    .and(cmp_mask_byte(op.d(), regs.rd(op.ra()), regs.rd(op.rb())));
            let still = regs.rd(op.rc()).andnot(leaving);
            regs.wr(op.rc(), still);
            let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp);
            st_set(&mut masks.stack, sp, next);
            let any = next_active.mask_any();
            all_active = any && next_active.mask_all();
            masks.active = next_active;
            if !any {
                Some(u32::from(op.imm()))
            } else {
                None
            }
        }
        // Second call sites for the outlined handlers `run` calls directly, keeping wasm-opt
        // from inlining them back into `run`.
        Tag::Dot3 => {
            exec_dot3_fast(&mut *regs.0, op);
            None
        }
        Tag::SqrtMulMulAdd => {
            exec_sqrt_mul_mul_add_fast(&mut *regs.0, op);
            None
        }
        Tag::MulMulAddExitVecBin2 => {
            let _ = exec_mul_mul_add_exit_vec_bin2(&mut *regs.0, masks, op, 0, true);
            None
        }
        Tag::Abs => {
            exec_abs_fast(&mut *regs.0, op);
            None
        }
        Tag::Fract => {
            exec_fract_fast(&mut *regs.0, op);
            None
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp as u64 & 0xFF) << 32) | (u64::from(all_active) << 40) | (back << 41)
}

/// Cold op bodies behind one outlined dispatcher: its several call sites keep `wasm-opt -O3`'s
/// single-caller inliner from pulling rare handlers back into `run`.
#[inline(never)]
fn exec_cold_fast(
    regs: &mut [Lane16; FAST_REG_CAP],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    fast_ops: &[FastOp],
    slow_ops: &[Op],
    masks: &mut LaneMasks,
    all_active: bool,
    op: FastOp,
    pc: usize,
) {
    match op.tag() {
        Tag::Slow => {
            if let Some(&slow) = slow_ops.get(op.imm() as usize) {
                exec_slow_op(
                    &mut regs[..],
                    ctx,
                    outs,
                    &masks.active,
                    all_active,
                    ctx.fragment,
                    slow,
                );
            }
        }
        // Kept as a second call site for the outlined handlers `run` also calls directly, so
        // `wasm-opt -O3`'s single-caller inliner leaves them out of `run`.
        Tag::Sample => {
            exec_sample_escape_fast(regs, ctx, &masks.active, slow_ops, op.imm() as usize)
        }
        Tag::Sample2DLod | Tag::TexelFetch2D => {
            exec_sampler_other_fast(regs, ctx, &masks.active, all_active, op);
        }
        Tag::SampleCubeLod => {
            sample_cube_lod_fast(regs, ctx, &masks.active, op.a(), op.b(), op.c(), op.d());
        }
        Tag::TextureSize2D => {
            texture_size_2d_fast(regs, ctx, op.a(), op.b(), op.c());
        }
        Tag::BitBin => exec_bitwise_fast(regs, op),
        Tag::RareMath | Tag::Mod | Tag::FloorMod | Tag::Trunc => {
            exec_math_fast(regs, ctx, slow_ops, op)
        }
        Tag::LoadUniformIndexed => {
            exec_load_uniform_indexed(regs, ctx.uniforms, op.a(), op.b(), op.imm(), op.c(), op.d())
        }
        Tag::LoadRegIndexed => {
            exec_load_reg_indexed(regs, op.a(), op.b(), op.imm(), op.c(), op.d())
        }
        Tag::ArgDot3 => exec_arg_dot3_fast(regs, &masks.active, all_active, op),
        Tag::ArgDot3VecFmsub2 => exec_arg_dot3_vec_fmsub2_fast(regs, &masks.active, all_active, op),
        Tag::ReduceDot3 => exec_reduce_dot3_fast(regs, &masks.active, all_active, op),
        Tag::MulAddUnaryMulFract => {
            let code = ((op.imm() >> 8) as u8) & 0x7F;
            if code == 0 {
                if (op.imm() >> 8) as u8 & 0x80 != 0 {
                    if all_active {
                        if op.imm() & 1 != 0 {
                            exec_sin_mul_fract_exact_slow(regs, op);
                        } else {
                            exec_sin_mul_fract_active(regs, op);
                        }
                    } else {
                        exec_sin_mul_fract_masked_fast(regs, &masks.active, op);
                    }
                } else {
                    exec_sin_mul_fract_alias_fast(regs, &masks.active, op);
                }
            } else {
                exec_mul_add_unary_mul_fract_other_fast(regs, &masks.active, op, code);
            }
        }
        Tag::MulAddUnary => {
            if (op.imm() >> 8) as u8 == 0 && op.imm() as u8 == op.a() {
                if all_active && op.imm() & 1 != 0 {
                    exec_mul_add_unary_sin_exact_slow(regs, op);
                } else {
                    exec_mul_add_unary_sin_fast(regs, &masks.active, all_active, op);
                }
            } else {
                let mut regs = FastRegs(regs);
                let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
                regs.wr(op.ra(), v);
                exec_unary_transcendental(
                    &mut regs,
                    (op.imm() >> 8) as u8,
                    u16::from(op.e()),
                    u16::from(op.imm() as u8),
                    &masks.active,
                );
            }
        }
        Tag::VecFmaddFloorFract => exec_vec_fmadd_floor_fract_fast(regs, op),
        Tag::BinaryMath => exec_transcendental_fast(regs, &masks.active, op, true),
        Tag::Rsqrt | Tag::Not | Tag::Select => {
            let mut regs = FastRegs(regs);
            let v = match op.tag() {
                Tag::Rsqrt => regs.rd(op.rb()).rsqrt(),
                Tag::Not => regs.rd(op.rb()).eq(Lane16::zero()),
                _ => Lane16::select(
                    mask_from_nonzero(regs.rd(op.rb())),
                    regs.rd(op.rc()),
                    regs.rd(op.rd()),
                ),
            };
            regs.wr(op.ra(), v);
        }
        Tag::VecFmadd => exec_vec_fmadd_fast(regs, &masks.active, op, all_active),
        Tag::VecMaskedFmaddS => exec_vec_masked_fmadd_s_fast(regs, &masks.active, op, all_active),
        Tag::VecFmsubS => exec_vec_fmsub_s_cold(regs, &masks.active, op, all_active),
        Tag::VecSelect => exec_vec_select_cold(regs, &masks.active, op, all_active),
        Tag::VecClampS => exec_vec_clamp_s_cold(regs, &masks.active, op, all_active),
        Tag::SubMulAdd => exec_sub_mul_add_cold(regs, op),
        Tag::MulAddMulAdd => exec_mul_add_mul_add_fast(regs, op),
        Tag::MulMax | Tag::SubMax | Tag::SubMin | Tag::DivLt | Tag::MaxMin => {
            exec_cold_math_pair(regs, op);
        }
        Tag::ArgDot3VecFmsub => {
            exec_arg_dot3_quads_fast(regs, &masks.active, all_active, op.a(), op.b(), op.c());
            let mut regs = FastRegs(regs);
            let s = regs.rd(u16::from(op.imm() as u8));
            let c = u16::from((op.imm() >> 8) as u8);
            let d = op.rd();
            let a = op.re();
            let v0 = regs.rd(a).mul_sub(s, regs.rd(c));
            regs.wr(d, v0);
            let v1 = regs.rd(a + 1).mul_sub(s, regs.rd(c + 1));
            regs.wr(d + 1, v1);
            let v2 = regs.rd(a + 2).mul_sub(s, regs.rd(c + 2));
            regs.wr(d + 2, v2);
        }
        // Second call sites for the fused handlers `run` also calls directly, so `wasm-opt -O3`
        // leaves them out of `run` instead of growing its frame and register pressure.
        Tag::Sample2DShadow => exec_sample_2d_shadow_fast(regs, ctx, &masks.active, all_active, op),
        Tag::VecBinSMulAddS => exec_vec_bin_s_mul_add_fast(regs, op),
        Tag::Vec3SubNorm3 => exec_vec3_sub_norm3(regs, op),
        Tag::VecBinNorm3 => exec_vec_bin_norm3(regs, op),
        Tag::Dot3Max => exec_dot3_max(regs, op),
        // Dead from `run`'s dispatch (it handles these tags directly); the extra call site
        // keeps wasm-opt -O3's single-caller inliner from pulling `exec_rare_fast` into `run`.
        Tag::MaskElseAdd
        | Tag::MaskElseAddPop
        | Tag::ExitIfCmp
        | Tag::MaskPopMaskedAdd
        | Tag::MaskPopIfCmp
        | Tag::EndIfExit
        | Tag::EndIfExitMul
        | Tag::MaskedAddMaskPopMaskedAddLoopEnd
        | Tag::MaskPushMov
        | Tag::MaskPushMov2 => {
            let _ = exec_rare_fast(regs, masks, op, 0, true, all_active, fast_ops, pc);
        }
        Tag::SubMulAddChain | Tag::VecBinSmoothU | Tag::MulChain3 => {
            let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
            let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
            match op.tag() {
                Tag::SubMulAddChain => exec_sub_mul_add_chain(regs, op, op2, op3),
                Tag::VecBinSmoothU => exec_vec_bin_smooth_u_chain(regs, op, op2, op3),
                _ => exec_mul_chain3(regs, op, op2, op3),
            }
        }
        Tag::ScalarSinChain => {
            let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
            if all_active {
                if op.imm() & 1 != 0 {
                    exec_scalar_sin_chain_exact_slow(regs, op, op2);
                } else {
                    exec_scalar_sin_chain_fast(regs, op, op2);
                }
            } else {
                exec_scalar_sin_chain_masked(regs, &masks.active, op, op2);
            }
        }
        // Second call sites for the remaining outlined handlers `run` calls directly.
        Tag::Sample2D => {
            exec_sample_2d_fast(
                regs,
                ctx,
                &masks.active,
                all_active,
                op.a(),
                op.b(),
                op.c(),
                op.d(),
            );
        }
        Tag::VecStoreOutput => {
            exec_vec_store(&*regs, ctx, outs, &masks.active, all_active, op);
        }
        Tag::LoadBuiltin => match ctx.builtins.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        Tag::LoadInput => match ctx.inputs.get(op.imm() as usize) {
            Some(v) => regs[usize::from(op.a())] = *v,
            None => exec_zero_fast(regs, op.a()),
        },
        Tag::MulFract => exec_mul_fract_fast(regs, op),
        Tag::VecBin => exec_vec_bin_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::VecBinS => exec_vec_bin_s_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::VecBinSMulSub => exec_vec_bin_s_mul_sub_fast(regs, op),
        Tag::VecBinSMulMul => exec_vec_bin_s_mul_mul_fast(regs, op),
        Tag::VecUn => exec_vec_un_fast(regs, &masks.active, slow_ops, pc, op, all_active),
        Tag::MaskedMov
        | Tag::MaskedMov2
        | Tag::MaskedSub
        | Tag::MaskedMul
        | Tag::MaskedMulAdd
        | Tag::MaskedClearIf
        | Tag::Step => exec_masked_fast(regs, &masks.active, all_active, op),
        Tag::Deriv => exec_deriv_fast(regs, op, ctx.deriv_scale.to_bits()),
        Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => exec_vec3_fast(regs, op),
        Tag::Norm3 => exec_norm3_fast(regs, op),
        _ => {}
    }
}

/// Executes a compiled fast program over the fixed register array.
#[inline(never)]
#[allow(clippy::too_many_lines)]
pub(super) fn run(
    fast_ops: &[FastOp],
    slow_ops: &[Op],
    mut regs: FastRegs<'_>,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active_in: Lane16,
) -> Lane16 {
    let fragment = ctx.fragment;
    let mut sp = 0usize;
    st_set(&mut masks.stack, 0, active_in);
    masks.active = active_in;
    let mut all_alive = true;
    let mut all_active = active_in.mask_all();
    let mut pc = 0usize;
    let mut back_jumps = 0u32;

    // Rare block entry/else/exit: one outlined wrapper keeps the shared ten-argument
    // `exec_loop_ctl` out of this frame. The returned word packs target, `sp` and `all_active`.
    macro_rules! loop_ctl {
        ($op:expr) => {{
            let packed =
                exec_loop_ctl_cold(&mut *regs.0, &mut *masks, $op, sp, all_alive, all_active);
            let target = packed as u32;
            sp = ((packed >> 32) & 0xFF) as usize;
            all_active = (packed >> 40) & 1 != 0;
            if target != u32::MAX {
                pc = target as usize;
                continue;
            }
        }};
    }
    // One exit: `discard` or a divergent `return vec4`, with the new lane state handed back.
    macro_rules! exit {
        ($op:expr) => {{
            let state = exec_exit_fast(
                &mut *regs.0,
                &mut *outs,
                &mut *masks,
                $op,
                sp,
                all_alive,
                all_active,
            );
            all_alive = state.all_alive;
            all_active = state.all_active;
            if state.stop {
                break;
            }
        }};
    }

    // `get` keeps every read in bounds, so the loop carries no `panic_bounds_check`.
    while let Some(&op) = fast_ops.get(pc) {
        match op.tag() {
            Tag::Slow => {
                if let Some(&slow) = slow_ops.get(op.imm() as usize) {
                    // Defensive second call site for `exec_uniform_span`; a packed span never
                    // takes this arm, and `wasm-opt -O3` needs two callers to keep it outlined.
                    if let Op::UniformSpan { len } = slow {
                        let len = usize::from(len);
                        if all_active {
                            if let Some(span) = fast_ops.get(pc + 1..pc + 1 + len) {
                                exec_uniform_span(span, ctx.const_pool, &mut *regs.0);
                                pc += 1 + len;
                                continue;
                            }
                        }
                    } else {
                        exec_cold_fast(
                            &mut *regs.0,
                            ctx,
                            &mut *outs,
                            fast_ops,
                            slow_ops,
                            &mut *masks,
                            all_active,
                            op,
                            pc,
                        );
                    }
                }
            }
            Tag::UniformSpan => {
                let len = usize::from(op.imm());
                // The scalar path is only sound on a full batch: a partial mask lets earlier
                // masked writes split the lanes, and the final splat would then overwrite them.
                if all_active {
                    if let Some(span) = fast_ops.get(pc + 1..pc + 1 + len) {
                        exec_uniform_span(span, ctx.const_pool, &mut *regs.0);
                        pc += 1 + len;
                        continue;
                    }
                }
            }
            Tag::LoadRegIndexed
            | Tag::ArgDot3
            | Tag::ArgDot3VecFmsub
            | Tag::ArgDot3VecFmsub2
            | Tag::ReduceDot3
            | Tag::Rsqrt
            | Tag::Not
            | Tag::Select
            | Tag::VecFmsubS
            | Tag::VecSelect
            | Tag::VecClampS
            | Tag::SubMulAdd => {
                exec_cold_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    fast_ops,
                    slow_ops,
                    &mut *masks,
                    all_active,
                    op,
                    pc,
                );
            }
            Tag::MulMax | Tag::SubMax | Tag::SubMin | Tag::DivLt | Tag::MaxMin => {
                exec_cold_math_pair(&mut *regs.0, op);
            }
            Tag::MulAddMulAdd => {
                exec_mul_add_mul_add_fast(&mut *regs.0, op);
            }
            Tag::ExitIfCmp => {
                let leaving =
                    masks
                        .active
                        .and(cmp_mask_byte(op.d(), regs.rd(op.ra()), regs.rd(op.rb())));
                let still = regs.rd(op.rc()).andnot(leaving);
                regs.wr(op.rc(), still);
                let next = st(&masks.stack, sp).and(mask_from_nonzero(still));
                let next_active = activate(next, masks.retired, all_alive);
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                let any = next_active.mask_any();
                all_active = any && next_active.mask_all();
                masks.active = next_active;
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
            }
            Tag::MaskElseAdd
            | Tag::MaskElseAddPop
            | Tag::MaskPopMaskedAdd
            | Tag::MaskPopIfCmp
            | Tag::EndIfExit
            | Tag::EndIfExitMul
            | Tag::MaskedAddMaskPopMaskedAddLoopEnd
            | Tag::MaskPushMov
            | Tag::MaskPushMov2 => {
                let packed = exec_rare_fast(
                    &mut *regs.0,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                    fast_ops,
                    pc,
                );
                let target = packed as u32;
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                if (packed >> 41) & 1 != 0 {
                    back_jumps += 1;
                    if back_jumps >= super::MAX_BACK_JUMPS {
                        break;
                    }
                }
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Tag::Sample => {
                exec_sample_escape_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    slow_ops,
                    op.imm() as usize,
                );
            }
            Tag::Sample2D => {
                exec_sample_2d_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    all_active,
                    op.a(),
                    op.b(),
                    op.c(),
                    op.d(),
                );
            }
            Tag::Sample2DShadow => {
                exec_sample_2d_shadow_fast(&mut *regs.0, ctx, &masks.active, all_active, op);
            }
            Tag::Sample2DLod | Tag::SampleCubeLod | Tag::TextureSize2D => {
                exec_sampler_other_fast(&mut *regs.0, ctx, &masks.active, all_active, op);
            }
            Tag::TexelFetch2D => {
                exec_texel_fetch_fast(
                    &mut *regs.0,
                    ctx,
                    &masks.active,
                    all_active,
                    op.ra(),
                    op.rb(),
                    op.rc(),
                    op.d(),
                    op.re(),
                );
            }
            Tag::RareMath | Tag::Trunc | Tag::Mod | Tag::FloorMod => {
                exec_math_fast(&mut *regs.0, ctx, slow_ops, op);
            }
            Tag::BitBin => {
                exec_bitwise_fast(&mut *regs.0, op);
            }
            Tag::LoadUniformIndexed => {
                exec_load_uniform_indexed(
                    &mut *regs.0,
                    ctx.uniforms,
                    op.a(),
                    op.b(),
                    op.imm(),
                    op.c(),
                    op.d(),
                );
            }
            Tag::UnaryMath => {
                exec_transcendental_fast(&mut *regs.0, &masks.active, op, false);
            }
            Tag::SinCos => {
                exec_sincos(&mut regs, op.ra(), op.rb(), op.rc(), &masks.active);
            }
            Tag::BinaryMath => {
                exec_transcendental_fast(&mut *regs.0, &masks.active, op, true);
            }
            Tag::Deriv => {
                exec_deriv_fast(&mut *regs.0, op, ctx.deriv_scale.to_bits());
            }
            Tag::VecLoadInput => {
                exec_vec_load(
                    &mut *regs.0,
                    ctx.inputs,
                    op.ra(),
                    usize::from(op.imm()),
                    op.b(),
                );
            }
            Tag::VecStoreOutput => {
                exec_vec_store(&*regs.0, ctx, &mut *outs, &masks.active, all_active, op);
            }
            Tag::LoadBuiltin => match ctx.builtins.get(op.imm() as usize) {
                Some(v) => *regs.slot_mut(op.a()) = *v,
                None => exec_zero_fast(&mut *regs.0, op.a()),
            },
            Tag::LoadInput => match ctx.inputs.get(op.imm() as usize) {
                Some(v) => *regs.slot_mut(op.a()) = *v,
                None => exec_zero_fast(&mut *regs.0, op.a()),
            },
            Tag::LoadInputStoreOutput => {
                exec_load_input_store_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &masks.active,
                    all_active,
                    op,
                );
            }
            Tag::StoreOutput => {
                let value = *regs.slot(op.a());
                let slot = usize::from(op.imm());
                if fragment {
                    if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
                        if all_active {
                            out[slot % 4] = value;
                        } else {
                            let old = out[slot % 4];
                            out[slot % 4] = Lane16::select(masks.active, value, old);
                        }
                    }
                } else if let Some(out) = outs.vert.as_mut().and_then(|out| out.get_mut(slot)) {
                    *out = value;
                }
            }
            Tag::Mov => {
                let v = *regs.slot(op.b());
                *regs.slot_mut(op.a()) = v;
            }
            Tag::LoadConst => {
                let bits = ctx.const_pool.get(op.imm() as usize).copied().unwrap_or(0);
                *regs.slot_mut(op.a()) = Lane16::splat_f32(f32::from_bits(bits));
            }
            Tag::Add => {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Sub => {
                let v = regs.rd(op.rb()).sub(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Mul => {
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                regs.wr(op.ra(), b.mul(c));
            }
            Tag::Div => {
                let v = regs.rd(op.rb()).div(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::MulAdd => {
                let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
                regs.wr(op.ra(), v);
            }
            Tag::Neg => {
                let v = regs.rd(op.rb()).neg();
                regs.wr(op.ra(), v);
            }
            Tag::Min => {
                let v = regs.rd(op.rb()).min(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Max => {
                let v = regs.rd(op.rb()).max(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Clamp => {
                let v = regs.rd(op.rb()).max(regs.rd(op.rc())).min(regs.rd(op.rd()));
                regs.wr(op.ra(), v);
            }
            Tag::Sqrt => {
                let v = regs.rd(op.rb()).sqrt();
                regs.wr(op.ra(), v);
            }
            Tag::SqrtMulMulAdd => {
                exec_sqrt_mul_mul_add_fast(&mut *regs.0, op);
            }
            Tag::Abs => {
                exec_abs_fast(&mut *regs.0, op);
            }
            Tag::Floor => {
                let v = regs.rd(op.rb()).floor();
                regs.wr(op.ra(), v);
            }
            Tag::Fract => {
                exec_fract_fast(&mut *regs.0, op);
            }
            Tag::Dot3 => {
                exec_dot3_fast(&mut *regs.0, op);
            }
            Tag::Cross3 | Tag::Reflect3 | Tag::Smoothstep => {
                exec_vec3_fast(&mut *regs.0, op);
            }
            Tag::Norm3 => {
                exec_norm3_fast(&mut *regs.0, op);
            }
            Tag::VecBinNorm3 => {
                exec_vec_bin_norm3(&mut *regs.0, op);
            }
            Tag::Dot3Max => {
                exec_dot3_max(&mut *regs.0, op);
            }
            Tag::VecMov => {
                unroll4!(
                    op.rd(),
                    |i| {
                        let v = regs.rd(op.rb() + i);
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
            }
            Tag::VecMaskedMov => {
                if all_active {
                    unroll4!(
                        op.rd(),
                        |i| {
                            let v = regs.rd(op.rb() + i);
                            regs.wr(op.ra() + i, v);
                        },
                        {
                            exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                        }
                    );
                } else {
                    let active = masks.active;
                    unroll4!(
                        op.rd(),
                        |i| {
                            let v = regs.rd(op.rb() + i);
                            let old = regs.rd(op.ra() + i);
                            regs.wr(op.ra() + i, Lane16::select(active, v, old));
                        },
                        {
                            exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                        }
                    );
                }
            }
            Tag::VecBin => {
                exec_vec_bin_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecBinS => {
                exec_vec_bin_s_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecBinSMulAddS => {
                exec_vec_bin_s_mul_add_fast(&mut *regs.0, op);
            }
            Tag::VecBinSMulSub => {
                exec_vec_bin_s_mul_sub_fast(&mut *regs.0, op);
            }
            Tag::VecBinSMulMul => {
                exec_vec_bin_s_mul_mul_fast(&mut *regs.0, op);
            }
            Tag::VecFmadd => {
                exec_vec_fmadd_fast(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::VecFmaddS => {
                let s = regs.rd(op.rc());
                unroll4!(
                    op.re(),
                    |i| {
                        let v = regs.rd(op.rb() + i).mul_add(s, regs.rd(op.rd() + i));
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
            }
            Tag::VecFmaddFloorFract => {
                if op.imm() & 0x8000 != 0 && ((op.imm() >> 8) & 0x7F) <= 4 {
                    exec_vec_fmadd_floor_fract_interleaved(&mut *regs.0, op);
                } else {
                    exec_cold_fast(
                        &mut *regs.0,
                        ctx,
                        &mut *outs,
                        fast_ops,
                        slow_ops,
                        &mut *masks,
                        all_active,
                        op,
                        pc,
                    );
                }
            }
            Tag::VecMixS => {
                let t = regs.rd(op.rd());
                unroll4!(
                    op.re(),
                    |i| {
                        let a = regs.rd(op.rb() + i);
                        let v = regs.rd(op.rc() + i).sub(a).mul_add(t, a);
                        regs.wr(op.ra() + i, v);
                    },
                    {
                        exec_vec_op_fast(&mut *regs.0, &masks.active, op, all_active);
                    }
                );
            }
            Tag::VecUn => {
                exec_vec_un_fast(&mut *regs.0, &masks.active, slow_ops, pc, op, all_active);
            }
            Tag::VecMaskedFmaddS => {
                exec_vec_masked_fmadd_s_fast(&mut *regs.0, &masks.active, op, all_active);
            }
            Tag::Lt => {
                let v = regs.rd(op.rb()).lt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Le => {
                let v = regs.rd(op.rb()).le(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Gt => {
                let v = regs.rd(op.rb()).gt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::GtGt => {
                let v = regs.rd(op.rb()).gt(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
                let b2 = u16::from(op.imm() as u8);
                let v2 = regs.rd(op.re()).gt(regs.rd(b2));
                regs.wr(op.rd(), v2);
            }
            Tag::Ge => {
                let v = regs.rd(op.rb()).ge(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Eq => {
                let v = regs.rd(op.rb()).eq(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Ne => {
                let v = regs.rd(op.rb()).ne(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::And => {
                let v = regs.rd(op.rb()).and(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::Or => {
                let v = regs.rd(op.rb()).or(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
            }
            Tag::OrMaskedClearIf => {
                let v = regs.rd(op.rb()).or(regs.rd(op.rc()));
                regs.wr(op.ra(), v);
                let mask = masks.active.and(mask_from_nonzero(regs.rd(op.re())));
                let old = regs.rd(op.rd());
                regs.wr(op.rd(), old.andnot(mask));
            }
            Tag::MaskedAdd => {
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let v = b.add(c);
                let out = if all_active {
                    v
                } else {
                    let old = if op.ra() == op.rb() {
                        b
                    } else if op.ra() == op.rc() {
                        c
                    } else {
                        regs.rd(op.ra())
                    };
                    Lane16::select(masks.active, v, old)
                };
                regs.wr(op.ra(), out);
            }
            Tag::MaskedMov
            | Tag::MaskedMov2
            | Tag::MaskedSub
            | Tag::MaskedMul
            | Tag::MaskedMulAdd
            | Tag::MaskedClearIf
            | Tag::Step => {
                exec_masked_fast(&mut *regs.0, &masks.active, all_active, op);
            }
            Tag::Jump => {
                back_jumps += 1;
                if back_jumps >= super::MAX_BACK_JUMPS {
                    break;
                }
                pc = op.imm() as usize;
                continue;
            }
            Tag::LoopPush => {
                loop_ctl!(op);
            }
            Tag::LoopLt => {
                let next = st(&masks.stack, sp).and(regs.rd(op.ra()).lt(regs.rd(op.rb())));
                let next_active = activate(next, masks.retired, all_alive);
                if !next_active.mask_any() {
                    pc = op.imm() as usize;
                    continue;
                }
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
            }
            Tag::MaskElse => {
                loop_ctl!(op);
            }
            Tag::ExitIf => {
                loop_ctl!(op);
            }
            Tag::LoopLtAnd => {
                let cond = regs
                    .rd(op.ra())
                    .lt(regs.rd(op.rb()))
                    .and(mask_from_nonzero(regs.rd(op.rc())));
                let next = st(&masks.stack, sp).and(cond);
                let next_active = if all_alive {
                    next
                } else {
                    next.andnot(masks.retired)
                };
                let any = next_active.mask_any();
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
            }
            Tag::LoopEnd => {
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = if all_alive {
                        parent
                    } else {
                        parent.andnot(masks.retired)
                    };
                    all_active = active.mask_all();
                    masks.active = active;
                }
                back_jumps += 1;
                if back_jumps >= super::MAX_BACK_JUMPS {
                    break;
                }
                pc = op.imm() as usize;
                continue;
            }
            Tag::MaskPopMaskedAddLoopEnd => {
                let popped = sp > 0;
                let (active1, all1) = if popped {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active1 = activate(parent, masks.retired, all_alive);
                    let all1 = active1.mask_all();
                    (active1, all1)
                } else {
                    (masks.active, all_active)
                };
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let v = b.add(c);
                let out = if all1 {
                    v
                } else {
                    let old = if op.ra() == op.rb() {
                        b
                    } else if op.ra() == op.rc() {
                        c
                    } else {
                        regs.rd(op.ra())
                    };
                    Lane16::select(active1, v, old)
                };
                regs.wr(op.ra(), out);
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = activate(parent, masks.retired, all_alive);
                    all_active = active.mask_all();
                    masks.active = active;
                } else if popped {
                    masks.active = active1;
                    all_active = all1;
                }
                back_jumps += 1;
                if back_jumps >= super::MAX_BACK_JUMPS {
                    break;
                }
                pc = op.imm() as usize;
                continue;
            }
            Tag::SubMulMaskedAddChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                let packed = exec_sub_mul_masked_add_chain(
                    &mut *regs.0,
                    &mut *masks,
                    op,
                    op2,
                    op3,
                    sp,
                    all_alive,
                );
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                let target = packed as u32;
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
                pc += 2;
            }
            Tag::SubMulAddChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_sub_mul_add_chain(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::VecBinSmoothU => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_vec_bin_smooth_u_chain(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::MulChain3 => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                let op3 = fast_ops.get(pc + 2).copied().unwrap_or(op);
                exec_mul_chain3(&mut *regs.0, op, op2, op3);
                pc += 2;
            }
            Tag::Vec3SubNorm3 => {
                exec_vec3_sub_norm3(&mut *regs.0, op);
                pc += 2;
            }
            Tag::ScalarSinChain => {
                let op2 = fast_ops.get(pc + 1).copied().unwrap_or(op);
                if all_active {
                    exec_scalar_sin_chain_fast(&mut *regs.0, op, op2);
                } else {
                    exec_scalar_sin_chain_masked(&mut *regs.0, &masks.active, op, op2);
                }
                pc += 1;
            }
            Tag::MulMulAddExitVecBin2 => {
                let packed =
                    exec_mul_mul_add_exit_vec_bin2(&mut *regs.0, &mut *masks, op, sp, all_alive);
                let target = packed as u32;
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Tag::MaskPush => {
                let next = st(&masks.stack, sp).and(mask_from_nonzero(regs.rd(op.ra())));
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                let active = if all_alive {
                    next
                } else {
                    next.andnot(masks.retired)
                };
                let any = active.mask_any();
                all_active = any && active.mask_all();
                masks.active = active;
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
            }
            Tag::IfCmp | Tag::IfCmpMov => {
                let next = st(&masks.stack, sp).and(cmp_mask_byte(
                    op.c(),
                    regs.rd(op.ra()),
                    regs.rd(op.rb()),
                ));
                push_depth(&mut sp);
                st_set(&mut masks.stack, sp, next);
                let active = if all_alive {
                    next
                } else {
                    next.andnot(masks.retired)
                };
                let any = active.mask_any();
                all_active = any && active.mask_all();
                masks.active = active;
                if !any {
                    pc = op.imm() as usize;
                    continue;
                }
                if op.tag() == Tag::IfCmpMov {
                    let v = regs.rd(op.re());
                    let old = regs.rd(op.rd());
                    regs.wr(
                        op.rd(),
                        if all_active {
                            v
                        } else {
                            Lane16::select(active, v, old)
                        },
                    );
                }
            }
            Tag::MaskPop => {
                if sp > 0 {
                    sp -= 1;
                    let parent = st(&masks.stack, sp);
                    let active = if all_alive {
                        parent
                    } else {
                        parent.andnot(masks.retired)
                    };
                    all_active = active.mask_all();
                    masks.active = active;
                }
            }
            Tag::VecLoadInputReturnVec4 => {
                let state = exec_vec_load_return_fast(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Tag::ReturnVec4 => {
                let src = op.ra();
                if fragment && all_active {
                    // `first_mut` keeps the primary vec4 reachable without a slice bounds check.
                    if let Some(out) = outs.frag.as_mut().and_then(|out| out.first_mut()) {
                        out[0] = regs.rd(src);
                        out[1] = regs.rd(src + 1);
                        out[2] = regs.rd(src + 2);
                        out[3] = regs.rd(src + 3);
                    }
                    break;
                }
                if fragment && sp == 0 && all_alive {
                    merge_frag_return(outs, &regs.0[..], src, &masks.active);
                    break;
                }
                let state = exec_return_vec4_slow(
                    &mut *regs.0,
                    ctx,
                    &mut *outs,
                    &mut *masks,
                    op,
                    sp,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Tag::Discard => {
                exit!(op);
            }
            Tag::MulFract => {
                exec_mul_fract_fast(&mut *regs.0, op);
            }
            Tag::SubMulAddFast => {
                let b = regs.rd(op.rb());
                let c = regs.rd(op.rc());
                let lo = regs.rd(op.re());
                let t = b.sub(c);
                let v = t.mul_add(lo, c);
                regs.wr(op.ra(), t);
                regs.wr(op.rd(), v);
            }
            Tag::MulAddUnary => {
                if (op.imm() >> 8) as u8 == 0 && op.imm() as u8 == op.a() {
                    exec_mul_add_unary_sin_fast(&mut *regs.0, &masks.active, all_active, op);
                } else {
                    let v = regs.rd(op.rb()).mul_add(regs.rd(op.rc()), regs.rd(op.rd()));
                    regs.wr(op.ra(), v);
                    exec_unary_transcendental(
                        &mut regs,
                        (op.imm() >> 8) as u8,
                        u16::from(op.e()),
                        u16::from(op.imm() as u8),
                        &masks.active,
                    );
                }
            }
            Tag::MulAddUnaryMulFract => {
                if (op.imm() >> 8) as u8 == 0x80 && all_active {
                    exec_sin_mul_fract_active(&mut *regs.0, op);
                } else {
                    exec_cold_fast(
                        &mut *regs.0,
                        ctx,
                        &mut *outs,
                        fast_ops,
                        slow_ops,
                        &mut *masks,
                        all_active,
                        op,
                        pc,
                    );
                }
            }
            Tag::SubMul => {
                let t = regs.rd(op.rb()).sub(regs.rd(op.rc()));
                regs.wr(op.ra(), t);
                let b = u16::from(op.imm() as u8);
                let v = regs.rd(op.re()).mul(regs.rd(b));
                regs.wr(op.rd(), v);
            }
            Tag::AddMul => {
                let b = regs.rd(op.rb());
                let c = if op.rc() == op.rb() {
                    b
                } else {
                    regs.rd(op.rc())
                };
                let t = b.add(c);
                let bimm = u16::from(op.imm() as u8);
                if op.imm() & 0x8000 != 0 {
                    let r = if bimm == op.ra() { t } else { regs.rd(bimm) };
                    regs.wr(op.ra(), t);
                    regs.wr(op.rd(), t.mul(r));
                } else {
                    regs.wr(op.ra(), t);
                    let l = if op.re() == op.ra() {
                        t
                    } else if op.re() == op.rb() {
                        b
                    } else if op.re() == op.rc() {
                        c
                    } else {
                        regs.rd(op.re())
                    };
                    let r = if bimm == op.re() {
                        l
                    } else if bimm == op.ra() {
                        t
                    } else if bimm == op.rb() {
                        b
                    } else if bimm == op.rc() {
                        c
                    } else {
                        regs.rd(bimm)
                    };
                    regs.wr(op.rd(), l.mul(r));
                }
            }
            Tag::MulMaskedMulAdd => {
                let m = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), m);
                let lo = u16::from(op.imm() as u8);
                let hi = u16::from((op.imm() >> 8) as u8);
                let v = regs.rd(op.re()).mul_add(regs.rd(lo), regs.rd(hi));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.rd()))
                };
                regs.wr(op.rd(), out);
            }
            Tag::MaskedAddMaskedMulAdd => {
                let v = regs.rd(op.rb()).add(regs.rd(op.rc()));
                let out = if all_active {
                    v
                } else {
                    Lane16::select(masks.active, v, regs.rd(op.ra()))
                };
                regs.wr(op.ra(), out);
                let lo = u16::from(op.imm() as u8);
                let hi = u16::from((op.imm() >> 8) as u8);
                let e = regs.rd(op.re());
                let l = regs.rd(lo);
                let h = regs.rd(hi);
                let v2 = e.mul_add(l, h);
                let out2 = if all_active {
                    v2
                } else {
                    let old2 = if op.rd() == lo {
                        l
                    } else if op.rd() == hi {
                        h
                    } else if op.rd() == op.re() {
                        e
                    } else {
                        regs.rd(op.rd())
                    };
                    Lane16::select(masks.active, v2, old2)
                };
                regs.wr(op.rd(), out2);
            }
            Tag::MulMulAdd => {
                let t = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                regs.wr(op.ra(), t);
                let b = u16::from(op.imm() as u8);
                let v = regs.rd(op.re()).mul_add(regs.rd(b), t);
                regs.wr(op.rd(), v);
            }
            Tag::Mul2 => {
                let v1 = regs.rd(op.rb()).mul(regs.rd(op.rc()));
                let v2 = regs.rd(op.rd()).mul(regs.rd(op.re()));
                regs.wr(op.ra(), v1);
                regs.wr(u16::from(op.imm() as u8), v2);
            }
            Tag::SubDivClamp => {
                let b = regs.rd(op.rb());
                let c = regs.rd(op.rc());
                let t = b.sub(c);
                regs.wr(op.ra(), t);
                let q = t.div(regs.rd(op.re()));
                regs.wr(op.rd(), q);
                let lo = regs.rd(u16::from(op.imm() as u8));
                let hi = regs.rd(u16::from((op.imm() >> 8) as u8));
                let v = q.max(lo).min(hi);
                regs.wr(op.ra(), v);
            }
            _ => {}
        }
        pc += 1;
    }
    // `discarded` is only written by an exit, which clears `all_alive`, so it is never stale here.
    if all_alive {
        Lane16::all_ones()
    } else {
        Lane16::all_ones().andnot(masks.discarded)
    }
}

#[cfg(test)]
mod tests {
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
    use crate::shader::vm::{FragmentBuiltins, ShaderVm, FAST_REG_CAP};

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

    fn assert_parity_masks(
        ops: Vec<Op>,
        num_regs: usize,
        consts: Vec<(u16, f32)>,
        masks: &[Lane16],
    ) {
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
            assert!(super::compile(&ops, &mut packed), "{op:?} encodes");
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
            assert!(super::compile(&ops, &mut packed), "{op:?} aliased encodes");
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
            super::compile(&ops, &mut packed),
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
        const SPRITE_FS: &str = r#"precision highp float;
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
        let fast = super::sin_lane16_fast(v);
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
        let prog = compile_and_link(VS, FS, GlApi::WebGl1, &[("aPos".into(), 0)])
            .expect("compile_and_link");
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

    /// Sampler whose cube-LOD and texture-size results depend on their inputs, so the direct
    /// `SampleCubeLod`/`TextureSize2D` writes are compared against the wide ops.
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
    }

    fn run_fast_op_case(
        op: Op,
        initial: &[Lane16; FAST_REG_CAP],
        active: Lane16,
        sampler: &dyn crate::shader::ir::TextureSampler,
    ) -> ([Lane16; FAST_REG_CAP], u8) {
        let mut compiled = Vec::new();
        assert!(super::compile(&[op], &mut compiled), "{op:?}");
        let tag = compiled[0].tag();
        let ctx = super::super::Ctx {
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
        let mut outs = super::super::Outs {
            vert: Some(&mut vert),
            frag: Some(&mut frag),
        };
        let mut masks = super::super::LaneMasks::new();
        super::run(
            &compiled,
            &[op],
            super::super::FastRegs(&mut actual),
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
        let partial =
            Lane16::from_array(core::array::from_fn(|i| i as f32)).lt(Lane16::splat_f32(7.0));
        let one_per_quad = Lane16([
            Lane4::mask_from_bools([true, false, false, false]),
            Lane4::mask_from_bools([false, true, false, false]),
            Lane4::mask_from_bools([false, false, true, false]),
            Lane4::mask_from_bools([false, false, false, true]),
        ]);
        let masks = [Lane16::all_ones(), partial, one_per_quad, parity_masks()[2]];
        let sampler = ProbeSampler;
        let ctx = super::super::Ctx {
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
                super::super::exec_sample(&mut expected, &ctx, &active, op);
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
                super::super::exec_rare_math(&mut expected, op, 1.0);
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

    /// Runs `ops` through the packed stream and the wide interpreter from the same initial
    /// registers and asserts every register matches bit for bit.
    fn assert_program_parity(ops: &[Op], initial: &[Lane16; FAST_REG_CAP], active: Lane16) {
        let mut compiled = Vec::new();
        assert!(super::compile(ops, &mut compiled), "program lowers");
        let ctx = super::super::Ctx {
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
        let mut outs_fast = super::super::Outs {
            vert: Some(&mut vert),
            frag: Some(&mut frag),
        };
        let mut vert_wide = [Lane16::zero(); 4];
        let mut frag_wide = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut outs_wide = super::super::Outs {
            vert: Some(&mut vert_wide),
            frag: Some(&mut frag_wide),
        };
        let mut masks_fast = super::super::LaneMasks::new();
        let mut masks_wide = super::super::LaneMasks::new();
        super::run(
            &compiled,
            ops,
            super::super::FastRegs(&mut fast_regs),
            &mut masks_fast,
            &ctx,
            &mut outs_fast,
            active,
        );
        let regs = super::super::SliceRegs(&mut wide_regs[..]);
        super::super::run_impl(regs, &mut masks_wide, &ctx, &mut outs_wide, ops, active);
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
        for r in 0..FAST_REG_CAP {
            initial[r] = Lane16::from_array(core::array::from_fn(|i| {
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
            assert!(super::compile(&[op], &mut compiled), "{op:?}");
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
        for r in 0..FAST_REG_CAP {
            initial[r] = Lane16::from_array(core::array::from_fn(|i| {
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
        initial[8] =
            Lane16::from_array(core::array::from_fn(|i| ((i * 7) % 13) as f32 * 0.2 + 0.1));
        initial[10] =
            Lane16::from_array(core::array::from_fn(|i| ((i * 3) % 11) as f32 * 0.15 - 0.7));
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
            assert!(super::compile(&ops, &mut compiled), "{ops:?}");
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
        for r in 0..FAST_REG_CAP {
            initial[r] = Lane16::from_array(core::array::from_fn(|i| {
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
}
