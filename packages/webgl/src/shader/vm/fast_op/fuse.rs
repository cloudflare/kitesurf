// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::SELF_SEED_SCORE;
use super::math_ops::dot3_disjoint;
use super::vec_ops::{
    FLAG_MULADD_MUL_LEFT, MARK_ADD_CMP, MARK_ADD_STEP, MARK_CHAIN_MUL, MARK_DIV_CLAMP,
    MARK_DIV_MIX_CHAIN, MARK_MAX_DIV, MARK_MULADD_CHAIN_MUL, MARK_MULADD_DIV, MARK_MULADD_SQRT,
    MARK_MULADD_SQRT3, MARK_MUL_MULADD, MARK_NEG_MAX, MARK_STEP_MUL,
};
use super::{FastOp, Tag};
use crate::shader::ir::{CmpOp, IntBinOp, VecBinOp, VecUnOp};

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
        (Tag::Lt, Tag::Or) | (Tag::Gt, Tag::Or) => {
            let cmp_dst = a.a();
            let other = if b.b() == cmp_dst {
                b.c()
            } else if b.c() == cmp_dst {
                b.b()
            } else {
                return None;
            };
            let marker = if a.tag() == Tag::Lt { 0x0200 } else { 0x0300 };
            Some(FastOp::new(
                Tag::DivLt,
                b.a(),
                a.b(),
                a.c(),
                other,
                cmp_dst,
                marker,
            ))
        }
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
        // Marker-encoded pairs share the outlined math-pair arm so `run` gains no new dispatch
        // arms; each handler preserves the sequential register reads and writes.
        (Tag::MulAdd, Tag::Sqrt) if b.b() == a.a() => Some(FastOp::new(
            Tag::SubMin,
            a.a(),
            a.b(),
            a.c(),
            a.d(),
            b.a(),
            MARK_MULADD_SQRT,
        )),
        (Tag::Step, Tag::Mul) if b.b() == a.a() || b.c() == a.a() => {
            let step_dst = a.a();
            let (other, left) = if b.b() == step_dst {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            Some(FastOp::new(
                Tag::SubMin,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                other,
                MARK_STEP_MUL | left,
            ))
        }
        (Tag::Add, Tag::Gt) | (Tag::Add, Tag::Lt) if b.b() == a.a() || b.c() == a.a() => {
            let add_dst = a.a();
            let (other, left) = if b.b() == add_dst {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            let kind = if b.tag() == Tag::Gt { 2u16 } else { 0u16 };
            Some(FastOp::new(
                Tag::SubMin,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                other,
                MARK_ADD_CMP | left | kind,
            ))
        }
        (Tag::Mul, Tag::Mul) if b.b() == a.a() || b.c() == a.a() => {
            let dst1 = a.a();
            let (other, left) = if b.b() == dst1 {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            if other == a.b() || other == a.c() {
                return None;
            }
            Some(FastOp::new(
                Tag::SubMax,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                other,
                MARK_CHAIN_MUL | left,
            ))
        }
        (Tag::Neg, Tag::Max) if b.b() == a.a() || b.c() == a.a() => {
            let neg_dst = a.a();
            let (other, first) = if b.b() == neg_dst {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            Some(FastOp::new(
                Tag::SubMax,
                a.a(),
                a.b(),
                b.a(),
                other,
                0,
                MARK_NEG_MAX | first,
            ))
        }
        (Tag::Add, Tag::Step) if b.b() == a.a() || b.c() == a.a() => {
            let add_dst = a.a();
            let (other, is_edge) = if b.b() == add_dst {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            Some(FastOp::new(
                Tag::SubMax,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                other,
                MARK_ADD_STEP | is_edge,
            ))
        }
        (Tag::Max, Tag::Div) if b.c() == a.a() => Some(FastOp::new(
            Tag::DivLt,
            b.a(),
            b.b(),
            a.a(),
            a.b(),
            a.c(),
            MARK_MAX_DIV,
        )),
        (Tag::Div, Tag::Clamp) if b.b() == a.a() => Some(FastOp::new(
            Tag::MaxMin,
            a.a(),
            a.b(),
            a.c(),
            b.a(),
            b.c(),
            MARK_DIV_CLAMP | u16::from(b.d()),
        )),
        (Tag::MulAdd, Tag::Div) if b.c() == a.a() => Some(FastOp::new(
            Tag::MaxMin,
            a.a(),
            a.b(),
            a.c(),
            a.d(),
            b.a(),
            MARK_MULADD_DIV | u16::from(b.b()),
        )),
        (Tag::MulAdd, Tag::Mul) if b.b() == a.a() || b.c() == a.a() => {
            let ma_dst = a.a();
            let (other, left) = if b.b() == ma_dst {
                (b.c(), 1u16)
            } else {
                (b.b(), 0u16)
            };
            let flag = if left != 0 { FLAG_MULADD_MUL_LEFT } else { 0 };
            Some(FastOp::new(
                Tag::MaxMin,
                a.a(),
                a.b(),
                a.c(),
                a.d(),
                b.a(),
                MARK_MULADD_CHAIN_MUL | flag | u16::from(other),
            ))
        }
        (Tag::Mul, Tag::MulAdd)
            if next != Tag::UnaryMath && b.d() != a.a() && (b.b() == a.a() || b.c() == a.a()) =>
        {
            let dst1 = a.a();
            let left = b.b() == dst1;
            let other = if left { b.c() } else { b.b() };
            let flag = if left { FLAG_MULADD_MUL_LEFT } else { 0 };
            Some(FastOp::new(
                Tag::MaxMin,
                a.a(),
                a.b(),
                a.c(),
                b.a(),
                other,
                MARK_MUL_MULADD | flag | u16::from(b.d()),
            ))
        }
        (Tag::VecClampS, Tag::Sample2DShadow)
            if a.e() == 2
                && a.a() != u8::MAX
                && b.imm() == 0
                && b.e() < 0x80
                && b.b() == a.a()
                && b.c() == a.a().wrapping_add(1) =>
        {
            Some(FastOp::new(
                Tag::Sample2DShadow,
                b.a(),
                a.a(),
                a.b(),
                b.d(),
                b.e() | 0x80,
                u16::from(a.c()) | (u16::from(a.d()) << 8),
            ))
        }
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
    // Squaring `Mul`, a `MulAdd` that multiplies by that square, and `Sqrt` of the result keep
    // the square, product and root in locals instead of round-tripping through the register file.
    if a.tag() == Tag::Mul
        && b.tag() == Tag::MulAdd
        && c.tag() == Tag::Sqrt
        && a.b() == a.c()
        && c.b() == b.a()
        && (b.b() == a.a() || b.c() == a.a())
    {
        let left = b.b() == a.a();
        let other = if left { b.c() } else { b.b() };
        let flag = if left { FLAG_MULADD_MUL_LEFT } else { 0 };
        return Some(FastOp::new(
            Tag::MaxMin,
            a.a(),
            a.b(),
            b.a(),
            other,
            c.a(),
            MARK_MULADD_SQRT3 | flag | u16::from(b.d()),
        ));
    }
    // Three consecutive `pow`s over contiguous register windows with one shared exponent
    // collapse into one `BinaryMath` word with a nonzero `e` count; `exec_pow_vec_fast` runs
    // the window with one uniform-exponent check and one splat.
    if a.tag() == Tag::BinaryMath
        && b.tag() == Tag::BinaryMath
        && c.tag() == Tag::BinaryMath
        && a.d() == 0
        && b.d() == 0
        && c.d() == 0
        && a.e() == 0
        && b.e() == 0
        && c.e() == 0
        && a.imm() == 0
        && b.imm() == 0
        && c.imm() == 0
    {
        let (dst, src, exp) = (a.a(), a.b(), a.c());
        if dst < 254
            && src < 254
            && b.a() == dst + 1
            && c.a() == dst + 2
            && b.b() == src + 1
            && c.b() == src + 2
            && b.c() == exp
            && c.c() == exp
            && !reg_in_window(exp, dst, 3)
            && ranges_disjoint_or_same(dst, src, 3)
        {
            return Some(FastOp::new(Tag::BinaryMath, dst, src, exp, 0, 3, 0));
        }
    }
    // `(v < lo) | (v > hi)` shares `v`, so the three ops pack into one marker `DivLt` word.
    if a.tag() == Tag::Lt && b.tag() == Tag::Gt && c.tag() == Tag::Or {
        let (lt_dst, v, lo) = (a.a(), a.b(), a.c());
        let (gt_dst, hi) = (b.a(), b.c());
        let or_matches =
            (c.b() == lt_dst && c.c() == gt_dst) || (c.b() == gt_dst && c.c() == lt_dst);
        if b.b() == v && lt_dst != gt_dst && v != lt_dst && hi != lt_dst && or_matches {
            return Some(FastOp::new(
                Tag::DivLt,
                c.a(),
                v,
                lo,
                hi,
                lt_dst,
                u16::from(gt_dst) | 0x0100,
            ));
        }
    }
    // `max(abs(a - b), other)` packs into one marker `MaxMin` word; the marker bit 9 keeps
    // the original operand order of the `Max`.
    if a.tag() == Tag::Sub && b.tag() == Tag::Abs && c.tag() == Tag::Max {
        let (sub_dst, sub_a, sub_b) = (a.a(), a.b(), a.c());
        let (abs_dst, abs_src) = (b.a(), b.b());
        let (mx, my) = (c.b(), c.c());
        if abs_src == sub_dst && (mx == abs_dst || my == abs_dst) {
            let (other, abs_first) = if mx == abs_dst {
                (my, true)
            } else {
                (mx, false)
            };
            let marker = 0x100 | if abs_first { 0 } else { 0x200 };
            return Some(FastOp::new(
                Tag::MaxMin,
                sub_dst,
                sub_a,
                sub_b,
                abs_dst,
                c.a(),
                u16::from(other) | marker,
            ));
        }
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
    let source_clashes_dest = |r: u8| dests.contains(&r);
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

/// Shared body and register-disjointness validation for float-counter and integer-counter
/// Mandelbrot escape loops. `extra_temps` are short-lived header/step temps (e.g. `IntBin(LtS)`,
/// `And`, `IntBin(Add)`) that may alias the body temps or each other, but not carried or
/// loop-invariant registers.
#[allow(clippy::too_many_arguments)]
fn check_loop_escape_body(
    chain: FastOp,
    sub_mul: FastOp,
    masked_add_chain: FastOp,
    iter_add: FastOp,
    i_reg: u8,
    limit_reg: u8,
    flag_reg: u8,
    step_reg: u8,
    extra_temps: &[u8],
) -> bool {
    if chain.tag() != Tag::SubMulMaskedAddChain
        || sub_mul.tag() != Tag::SubMul
        || masked_add_chain.tag() != Tag::MaskedAddMaskedMulAdd
        || iter_add.tag() != Tag::MaskedAdd
    {
        return false;
    }
    let (ra7, rb7, rc7, rd7) = (chain.a(), chain.b(), chain.c(), chain.d());
    let zy = rb7.wrapping_add(1);
    let ra7n = ra7.wrapping_add(1);
    let (ra8, re8) = (sub_mul.a(), sub_mul.e());
    let ma_dst = masked_add_chain.a();
    let mm_dst = masked_add_chain.d();
    let op3_c = masked_add_chain.c();
    let lo = masked_add_chain.imm() as u8;
    let hi = (masked_add_chain.imm() >> 8) as u8;
    let (iter_dst, iter_a, iter_b) = (iter_add.a(), iter_add.b(), iter_add.c());
    if sub_mul.b() != ra7
        || sub_mul.c() != ra7n
        || sub_mul.d() != ra7
        || sub_mul.imm() as u8 != rb7
        || masked_add_chain.b() != ra8
        || masked_add_chain.e() != ra7
        || ma_dst != rb7
        || mm_dst != zy
        || lo != zy
    {
        return false;
    }
    if flag_reg != rd7 || iter_a != iter_dst || iter_b == iter_dst || step_reg == i_reg {
        return false;
    }
    let temps = [ra7, ra7n, ra8];
    if temps[0] == temps[1] || temps[0] == temps[2] || temps[1] == temps[2] {
        return false;
    }
    let carried = [rb7, zy, rd7, iter_dst, i_reg];
    for (k, &r) in carried.iter().enumerate() {
        if carried[..k].contains(&r) || temps.contains(&r) {
            return false;
        }
    }
    let written = [rb7, zy, rd7, iter_dst, i_reg, ra7, ra7n, ra8];
    let consts = [limit_reg, rc7, re8, op3_c, hi, iter_b, step_reg];
    if consts.iter().any(|r| written.contains(r)) {
        return false;
    }
    !extra_temps
        .iter()
        .any(|r| carried.contains(r) || consts.contains(r))
}

/// Fuses a constant-bound `LoopLtAnd` loop whose body is the Mandelbrot escape chain, an
/// accumulator increment and the counter/loop-end tail into one super-op. The head keeps the
/// header fields and the five following words stay in the stream so jumps into the tail still
/// execute the original ops; `run` advances past them after the helper finishes.
fn fuse_loop_escape(raw: &[FastOp], i: usize) -> Option<FastOp> {
    let hdr = raw[i];
    let chain = raw[i + 1];
    let sub_mul = raw[i + 2];
    let masked_add_chain = raw[i + 3];
    let iter_add = raw[i + 4];
    let loop_end = raw[i + 5];
    if hdr.tag() != Tag::LoopLtAnd || loop_end.tag() != Tag::MaskPopMaskedAddLoopEnd {
        return None;
    }
    // The back edge returns to this header, the exit lands on the op after the loop end, and the
    // chain's all-escaped skip target is the loop-end tail.
    if usize::from(loop_end.imm()) != i
        || usize::from(hdr.imm()) != i + 6
        || usize::from(chain.imm()) != i + 5
    {
        return None;
    }
    let (end_a, end_b, end_c) = (loop_end.a(), loop_end.b(), loop_end.c());
    let (hdr_a, hdr_b, hdr_c) = (hdr.a(), hdr.b(), hdr.c());
    if hdr_a != end_a || end_b != end_a {
        return None;
    }
    if !check_loop_escape_body(
        chain,
        sub_mul,
        masked_add_chain,
        iter_add,
        hdr_a,
        hdr_b,
        hdr_c,
        end_c,
        &[],
    ) {
        return None;
    }
    Some(FastOp::new(
        Tag::LoopEscapeChain,
        hdr_a,
        hdr_b,
        hdr_c,
        0,
        0,
        0,
    ))
}

/// Fuses an integer-counter `for (int i = 0; i < N; i++)` Mandelbrot escape loop whose header is
/// `IntBin(LtS)` + `And` + `LoopPush` and whose tail is `MaskPop` + `IntBin(Add)` + `MaskedMov`
/// and `LoopEnd`. Encodes `d = 1` on `Tag::LoopEscapeChain` and leaves the ten trailing words in
/// place for `exec_loop_escape_chain::<true>` and any jump into the tail.
fn fuse_loop_escape_int(raw: &[FastOp], i: usize) -> Option<FastOp> {
    let hdr_cmp = raw[i];
    let hdr_and = raw[i + 1];
    let hdr_push = raw[i + 2];
    let chain = raw[i + 3];
    let sub_mul = raw[i + 4];
    let masked_add_chain = raw[i + 5];
    let iter_add = raw[i + 6];
    let mask_pop = raw[i + 7];
    let step_add = raw[i + 8];
    let step_mov = raw[i + 9];
    let loop_end = raw[i + 10];
    if hdr_cmp.tag() != Tag::IntBin
        || hdr_cmp.d() != IntBinOp::LtS as u8
        || hdr_and.tag() != Tag::And
        || hdr_push.tag() != Tag::LoopPush
        || mask_pop.tag() != Tag::MaskPop
        || step_add.tag() != Tag::IntBin
        || step_add.d() != IntBinOp::Add as u8
        || step_mov.tag() != Tag::MaskedMov
        || loop_end.tag() != Tag::LoopEnd
    {
        return None;
    }
    if usize::from(loop_end.imm()) != i
        || usize::from(hdr_push.imm()) != i + 11
        || usize::from(chain.imm()) != i + 7
    {
        return None;
    }
    let (t_reg, i_reg, limit_reg) = (hdr_cmp.a(), hdr_cmp.b(), hdr_cmp.c());
    let u_reg = hdr_and.a();
    let flag_reg = if hdr_and.b() == t_reg && hdr_and.c() != t_reg {
        hdr_and.c()
    } else if hdr_and.c() == t_reg && hdr_and.b() != t_reg {
        hdr_and.b()
    } else {
        return None;
    };
    if hdr_push.a() != u_reg {
        return None;
    }
    let tmp_reg = step_add.a();
    let step_reg = if step_add.b() == i_reg {
        step_add.c()
    } else if step_add.c() == i_reg {
        step_add.b()
    } else {
        return None;
    };
    if step_mov.a() != i_reg || step_mov.b() != tmp_reg {
        return None;
    }
    if !check_loop_escape_body(
        chain,
        sub_mul,
        masked_add_chain,
        iter_add,
        i_reg,
        limit_reg,
        flag_reg,
        step_reg,
        &[t_reg, u_reg, tmp_reg],
    ) {
        return None;
    }
    Some(FastOp::new(
        Tag::LoopEscapeChain,
        i_reg,
        limit_reg,
        flag_reg,
        1,
        0,
        0,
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

/// Fuses `VecBin Mul`, `VecBinS Div` of that result and a `VecBinSMulAddS` mix of the division
/// result into one chain whose next two words carry the original `VecBinS` and `VecBinSMulAddS`.
fn fuse_vec_bin_div_mix_chain(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::VecBin || b.tag() != Tag::VecBinS || c.tag() != Tag::VecBinSMulAddS {
        return None;
    }
    let count = a.d();
    if count == 0
        || count > 4
        || a.e() != VecBinOp::Mul as u8
        || b.e() != VecBinOp::Div as u8
        || b.d() != count
        || (c.imm() as u8) != count
        || b.b() != a.a()
        || c.b() != b.a()
    {
        return None;
    }
    Some(FastOp::new(
        Tag::VecBinSmoothU,
        a.a(),
        a.b(),
        a.c(),
        a.d(),
        a.e(),
        MARK_DIV_MIX_CHAIN,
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

/// Replaces a matched float `LoopLtAnd` or integer `IntBin(LtS)` loop header with its
/// whole-loop super-op; the trailing words stay in place so jumps into the loop body still execute
/// the original ops.
fn fuse_loops(ops: &[FastOp]) -> Vec<FastOp> {
    let mut out = ops.to_vec();
    let mut i = 0usize;
    while i < ops.len() {
        if ops[i].tag() == Tag::LoopLtAnd && i + 6 <= ops.len() {
            if let Some(head) = fuse_loop_escape(ops, i) {
                out[i] = head;
                i += 6;
                continue;
            }
        }
        if ops[i].tag() == Tag::IntBin && i + 11 <= ops.len() {
            if let Some(head) = fuse_loop_escape_int(ops, i) {
                out[i] = head;
                i += 11;
                continue;
            }
        }
        if ops[i].tag() == Tag::LoopEscapeChain {
            let len = if ops[i].d() != 0 { 11 } else { 6 };
            if i + len <= ops.len() {
                i += len;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Applies the adjacent-op peepholes until no rule fires, remapping jump targets and keeping
/// uniform spans intact.
pub(super) fn fuse_ops(raw: &[FastOp]) -> Option<Vec<FastOp>> {
    let mut cur = fuse_pass(raw)?;
    for _ in 0..3 {
        let next = fuse_pass(&cur)?;
        if next.len() == cur.len() {
            return Some(fuse_loops(&next));
        }
        cur = next;
    }
    Some(fuse_loops(&cur))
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
            if let Some(head) = fuse_vec_bin_div_mix_chain(raw[i], raw[i + 1], raw[i + 2]) {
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
