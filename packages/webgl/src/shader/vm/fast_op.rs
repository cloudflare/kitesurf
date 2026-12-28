// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact 8-byte fast bytecode for the hot VM interpreter. When `num_regs <= FAST_REG_CAP` and
//! every jump target fits `u16`, each `Op` encodes as one `FastOp`: register operands are single
//! bytes (so the interpreter never masks them) and the hot ALU, dot3, compare, mask, loop and
//! return ops dispatch without re-reading `Op`; cold ops keep their `Op` in shared handlers.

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
    pub(crate) const LoopEscapeChain: u8 = 140;
    pub(crate) const IntBin: u8 = 141;
    pub(crate) const IntUn: u8 = 142;
    pub(crate) const SampleCube: u8 = 143;
    pub(crate) const MaskDiscard: u8 = 144;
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
    pub(crate) fn e(self) -> u8 {
        (self.0 >> 40) as u8
    }

    #[inline(always)]
    pub(crate) fn imm(self) -> u16 {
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

mod chains;
mod cold_ops;
mod dispatch;
mod encode;
mod fuse;
mod math_ops;
mod sample_ops;
mod span_ops;
mod vec_ops;

#[cfg(test)]
mod tests;

pub(crate) use encode::try_lower;
pub(super) use dispatch::run;
pub(super) use encode::compile;
pub(super) use math_ops::cmp_from;

#[cfg(test)]
pub(super) use math_ops::{sin_fast_lane4, sin_lane16_fast};
