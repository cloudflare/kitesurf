// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{FAST_REG_CAP, SELF_SEED_SCORE};
use super::fuse::fuse_ops;
use super::math_ops::dot3_disjoint;
use super::{FastOp, Tag};
use crate::shader::ir::{CmpOp, Op, VecBinOp, VecUnOp};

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
        Op::SampleCube {
            dst,
            sampler,
            x,
            y,
            z,
        } => {
            if dst < FAST_REG_CAP as u16 - 3
                && x < FAST_REG_CAP as u16
                && y < FAST_REG_CAP as u16
                && z < FAST_REG_CAP as u16
            {
                Some(FastOp::new(
                    Tag::SampleCube,
                    dst as u8,
                    x as u8,
                    y as u8,
                    z as u8,
                    sampler,
                    0,
                ))
            } else {
                Some(FastOp::new(Tag::Sample, 0, 0, 0, 0, 0, idx))
            }
        }
        // The remaining W34 texture ops stay on the shared cold sampler path: they re-read their
        // wide op and never add a dispatch arm (or a register window) to the hot loop.
        Op::Sample2DArray { .. }
        | Op::Sample2DArrayLod { .. }
        | Op::SampleCubeShadow { .. }
        | Op::Sample2DArrayShadow { .. }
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
        Op::IntBin { op, dst, a, b } => rr(Tag::IntBin, dst, a, b, u16::from(op as u8), 0, 0),
        Op::IntUn { op, dst, src } => rr(Tag::IntUn, dst, src, u16::from(op as u8), 0, 0, 0),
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

/// Compiles `ops` into `out`; false when a register or target does not fit the packed form.
pub(in crate::shader::vm) fn compile(ops: &[Op], out: &mut Vec<FastOp>) -> bool {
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
pub(super) fn span_tag_supported(tag: u8) -> bool {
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
            | Tag::IntBin
            | Tag::IntUn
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
