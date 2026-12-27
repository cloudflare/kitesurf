// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{FAST_REG_CAP, SELF_SEED_SCORE};
use super::fuse::fuse_ops;
use super::math_ops::dot3_disjoint;
use super::{FastOp, Tag};
use crate::shader::ir::{CmpOp, Op, VecBinOp, VecUnOp};

/// `FAST_REG_CAP` as a `u16` register bound, and the same bound three slots down for the
/// four-register output windows of the sampler ops.
const RCAP: u16 = FAST_REG_CAP as u16;
const RCAP3: u16 = FAST_REG_CAP as u16 - 3;

/// A register operand, rejected when it does not fit one byte.
fn reg(r: u16) -> Option<u8> {
    if r <= u8::MAX as u16 {
        Some(r as u8)
    } else {
        None
    }
}

fn vec_reg(r: u16, count: u8) -> Option<u16> {
    if r < RCAP && r + u16::from(count) <= RCAP {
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

/// An escape word: `Slow`, `Sample` and `RareMath` re-read the wide `Op` at `idx`.
fn esc(tag: u8, idx: u16) -> Option<FastOp> {
    Some(FastOp::new(tag, 0, 0, 0, 0, 0, idx))
}

/// Packs a three-register op, escaping to `cold` when a register needs more than one byte.
fn r3(tag: u8, cold: u8, dst: u16, a: u16, b: u16, idx: u16) -> Option<FastOp> {
    match (reg(dst), reg(a), reg(b)) {
        (Some(d), Some(x), Some(y)) => Some(FastOp::new(tag, d, x, y, 0, 0, 0)),
        _ => esc(cold, idx),
    }
}

/// Packs a two-register op, escaping to `cold` when a register needs more than one byte.
fn r2(tag: u8, cold: u8, dst: u16, src: u16, idx: u16) -> Option<FastOp> {
    match (reg(dst), reg(src)) {
        (Some(d), Some(s)) => Some(FastOp::new(tag, d, s, 0, 0, 0, 0)),
        _ => esc(cold, idx),
    }
}

/// Packs a three-window vector op, escaping to `RareMath` when a window overruns the file.
fn r3w(tag: u8, dst: u16, a: u16, b: u16, idx: u16) -> Option<FastOp> {
    if vec_reg(dst, 3).is_some() && vec_reg(a, 3).is_some() && vec_reg(b, 3).is_some() {
        r3(tag, Tag::RareMath, dst, a, b, idx)
    } else {
        esc(Tag::RareMath, idx)
    }
}

/// Packs a branch op: `rs` holds the register operands for `a..`, `n` how many are live, and
/// `extra` an opcode byte for slot `extra.0` (skipped when the slot index is zero).
fn br(tag: u8, rs: [u16; 3], n: usize, extra: (usize, u8), target: u32) -> Option<FastOp> {
    let mut f = [0u8; 5];
    for (i, &r) in rs.iter().take(n).enumerate() {
        f[i] = reg(r)?;
    }
    if extra.0 != 0 {
        f[extra.0] = extra.1;
    }
    Some(FastOp::new(tag, f[0], f[1], f[2], f[3], 0, tgt(target)?))
}

/// One vector operand slot: a `count`-wide register window when `window`, else a plain byte.
fn vw(r: u16, count: u8, window: bool) -> Option<u8> {
    if window {
        vec_reg(r, count).map(|x| x as u8)
    } else {
        reg(r)
    }
}

/// Packs a vector op whose lane count rides in `d` and whose opcode byte rides in `e`: `w` holds
/// the `a..c` slots and bit `i` of `mask` marks slot `i` as a `count`-wide window.
fn vop_d(tag: u8, count: u8, w: [u16; 3], mask: u8, e: u16) -> Option<FastOp> {
    Some(FastOp::new(
        tag,
        vw(w[0], count, mask & 1 != 0)?,
        vw(w[1], count, mask & 2 != 0)?,
        vw(w[2], count, mask & 4 != 0)?,
        reg(u16::from(count))?,
        reg(e)?,
        0,
    ))
}

/// Packs a vector op whose lane count rides in `e`: `w` holds the `a..d` slots and bit `i` of
/// `mask` marks slot `i` as a `count`-wide window.
fn vop_e(tag: u8, count: u8, w: [u16; 4], mask: u8) -> Option<FastOp> {
    Some(FastOp::new(
        tag,
        vw(w[0], count, mask & 1 != 0)?,
        vw(w[1], count, mask & 2 != 0)?,
        vw(w[2], count, mask & 4 != 0)?,
        vw(w[3], count, mask & 8 != 0)?,
        count,
        0,
    ))
}

/// Packs a sampler op when `ok`; otherwise the program keeps the shared cold sampler path.
fn tex_op(tag: u8, f: [u16; 5], ok: bool, idx: u16) -> Option<FastOp> {
    if !ok {
        return esc(Tag::Sample, idx);
    }
    Some(FastOp::new(
        tag, f[0] as u8, f[1] as u8, f[2] as u8, f[3] as u8, f[4] as u8, 0,
    ))
}

/// True when every register in `rs` stays inside the fixed register file.
fn in_file<const N: usize>(rs: [u16; N]) -> bool {
    rs.iter().all(|&r| r < RCAP)
}

/// Packs an indexed register-file load, escaping to the wide stream when a field is too wide.
fn load_indexed(
    tag: u8,
    dst: u16,
    base: u16,
    index: u16,
    stride: u8,
    len: u16,
    idx: u16,
) -> Option<FastOp> {
    match (reg(dst), reg(index), u8::try_from(len).ok()) {
        (Some(d), Some(i), Some(n)) => Some(FastOp::new(tag, d, i, stride, n, 0, base)),
        _ => esc(Tag::Slow, idx),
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
                return esc(Tag::Slow, idx);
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
                return esc(Tag::Slow, idx);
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
        // The sampler ops pack only when their output window and inputs fit the fixed register
        // file; otherwise the program keeps the shared cold sampler path.
        Op::Sample2D { dst, sampler, u, v } => tex_op(
            Tag::Sample2D,
            [dst, u, v, sampler.into(), 0],
            dst < RCAP3 && in_file([u, v]),
            idx,
        ),
        Op::Sample2DLod {
            dst,
            sampler,
            u,
            v,
            lod,
        } => tex_op(
            Tag::Sample2DLod,
            [dst, u, v, sampler.into(), lod],
            dst < RCAP3 && in_file([u, v, lod]),
            idx,
        ),
        Op::TexelFetch2D {
            dst,
            sampler,
            x,
            y,
            lod,
        } => tex_op(
            Tag::TexelFetch2D,
            [dst, x, y, sampler.into(), lod],
            dst < RCAP3 && in_file([x, y, lod]),
            idx,
        ),
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => tex_op(
            Tag::Sample2DShadow,
            [dst, u, v, ref_z, sampler.into()],
            in_file([dst, u, v, ref_z]),
            idx,
        ),
        Op::TextureSize2D { dst, sampler, lod } => tex_op(
            Tag::TextureSize2D,
            [dst, sampler.into(), lod, 0, 0],
            dst < RCAP - 1 && lod < RCAP,
            idx,
        ),
        Op::SampleCubeLod {
            dst,
            sampler,
            dir,
            lod,
        } => tex_op(
            Tag::SampleCubeLod,
            [dst, dir, lod, sampler.into(), 0],
            dst < RCAP3 && dir < RCAP - 2 && lod < RCAP,
            idx,
        ),
        Op::SampleCube {
            dst,
            sampler,
            x,
            y,
            z,
        } => tex_op(
            Tag::SampleCube,
            [dst, x, y, z, sampler.into()],
            dst < RCAP3 && in_file([x, y, z]),
            idx,
        ),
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
        | Op::TextureSize3D { .. } => esc(Tag::Sample, idx),
        Op::DfDx { dst, src } => rr(Tag::Deriv, dst, src, 0, 0, 0, 0),
        Op::DfDy { dst, src } => rr(Tag::Deriv, dst, src, 1, 0, 0, 0),
        Op::Fwidth { dst, src } => rr(Tag::Deriv, dst, src, 2, 0, 0, 0),
        Op::Mod { dst, a, b } => r3(Tag::Mod, Tag::RareMath, dst, a, b, idx),
        Op::FloorMod { dst, a, b } => r3(Tag::FloorMod, Tag::RareMath, dst, a, b, idx),
        Op::Trunc { dst, src } => r2(Tag::Trunc, Tag::RareMath, dst, src, idx),
        Op::Sign { .. } | Op::Ceil { .. } | Op::Round { .. } => esc(Tag::RareMath, idx),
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
            esc(Tag::Slow, idx)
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
        } => load_indexed(Tag::LoadUniformIndexed, dst, base, index, stride, len, idx),
        Op::LoadRegIndexed {
            dst,
            base,
            idx: index,
            stride,
            len,
        } => load_indexed(Tag::LoadRegIndexed, dst, base, index, stride, len, idx),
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
        Op::Cross3 { dst, a, b } => r3w(Tag::Cross3, dst, a, b, idx),
        Op::Reflect3 { dst, i, n } => r3w(Tag::Reflect3, dst, i, n, idx),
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
                base < RCAP && end < RCAP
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
                esc(Tag::RareMath, idx)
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
            let disjoint = count == 4
                && score == SELF_SEED_SCORE
                && cmp == CmpOp::Gt
                && dot3_disjoint(dst as u8, dir as u8, base as u8, 3, 12);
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
            let disjoint = count == 4 && dot3_disjoint(dst as u8, dir as u8, base as u8, 1, 12);
            let e = u16::from(is_min) | (u16::from(disjoint) << 7);
            rr(Tag::ReduceDot3, dst, dir, base, u16::from(count), e, 0)
        }
        Op::Norm3 { dst, src } => rr(Tag::Norm3, dst, src, 0, 0, 0, 0),
        Op::VecMov { count, dst, src } => vop_d(Tag::VecMov, count, [dst, src, 0], 0b11, 0),
        Op::VecMaskedMov { count, dst, src } => {
            vop_d(Tag::VecMaskedMov, count, [dst, src, 0], 0b11, 0)
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => vop_d(Tag::VecBin, count, [dst, a, b], 0b111, op as u16),
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => vop_d(Tag::VecBinS, count, [dst, a, s], 0b11, op as u16),
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => vop_d(Tag::VecUn, count, [dst, src, 0], 0b11, op as u16),
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => vop_e(Tag::VecFmaddS, count, [dst, a, s, c], 0b1011),
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => vop_e(Tag::VecMaskedFmaddS, count, [dst, a, s, c], 0b1011),
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => vop_e(Tag::VecFmadd, count, [dst, a, b, c], 0b1111),
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => vop_e(Tag::VecFmsubS, count, [dst, a, s, c], 0b1011),
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => vop_e(Tag::VecSelect, count, [dst, cond, t, f], 0b1101),
        // The fused `mix`/`clamp` forms keep every intermediate in Wasm `v128` locals.
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => vop_e(Tag::VecMixS, count, [dst, a, b, t], 0b0111),
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => vop_e(Tag::VecClampS, count, [dst, src, lo, hi], 0b0011),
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
        Op::Jump { target } => br(Tag::Jump, [0; 3], 0, (0, 0), target),
        Op::LoopPush { cond, exit } => br(Tag::LoopPush, [cond, 0, 0], 1, (0, 0), exit),
        Op::LoopLt { a, b, exit } => br(Tag::LoopLt, [a, b, 0], 2, (0, 0), exit),
        Op::LoopLtAnd { a, b, flag, exit } => br(Tag::LoopLtAnd, [a, b, flag], 3, (0, 0), exit),
        Op::LoopEnd { target } => br(Tag::LoopEnd, [0; 3], 0, (0, 0), target),
        Op::MaskPush { cond, skip } => br(Tag::MaskPush, [cond, 0, 0], 1, (0, 0), skip),
        Op::IfCmp { op, a, b, skip } => br(Tag::IfCmp, [a, b, 0], 2, (2, op as u8), skip),
        Op::MaskElse { skip } => br(Tag::MaskElse, [0; 3], 0, (0, 0), skip),
        Op::MaskPop => br(Tag::MaskPop, [0; 3], 0, (0, 0), 0),
        Op::ExitIf { cond, flag, skip } => br(Tag::ExitIf, [cond, flag, 0], 2, (0, 0), skip),
        Op::ExitIfCmp {
            op,
            a,
            b,
            flag,
            skip,
        } => br(Tag::ExitIfCmp, [a, b, flag], 3, (3, op as u8), skip),
        Op::EndIfExit { flag, skip } => br(Tag::EndIfExit, [flag, 0, 0], 1, (0, 0), skip),
        Op::ReturnVec4 { src } => br(Tag::ReturnVec4, [src, 0, 0], 1, (0, 0), 0),
        Op::Discard => br(Tag::Discard, [0; 3], 0, (0, 0), 0),
        // `len` counts the packed ops that follow, so the marker itself is self-contained.
        Op::UniformSpan { len } => Some(FastOp::new(Tag::UniformSpan, 0, 0, 0, 0, 0, len)),
        // Every cold op shares one out-of-line handler keyed by its `Op` index.
        _ => esc(Tag::Slow, idx),
    }
}

/// Encodes every op of `ops` into packed words, or `None` when one does not fit the form.
fn encode_all(ops: &[Op]) -> Option<Vec<FastOp>> {
    if ops.len() > u16::MAX as usize {
        return None;
    }
    let mut raw = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().copied().enumerate() {
        raw.push(encode(op, idx as u16)?);
    }
    Some(raw)
}

/// Compiles `ops` into `out`; false when a register or target does not fit the packed form.
pub(in crate::shader::vm) fn compile(ops: &[Op], out: &mut Vec<FastOp>) -> bool {
    out.clear();
    let Some(raw) = encode_all(ops) else {
        return false;
    };
    if !spans_supported(&raw) {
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
        None => false,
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

/// Tags `exec_uniform_span` can evaluate on one `Lane4`. The span emitter only admits these ops,
/// so a missing tag here means the stream must keep the wide interpreter.
const SPAN_TAGS: &[u8] = &[
    Tag::Mov,
    Tag::LoadConst,
    Tag::Add,
    Tag::Sub,
    Tag::Mul,
    Tag::Div,
    Tag::MulAdd,
    Tag::Neg,
    Tag::Min,
    Tag::Max,
    Tag::Sqrt,
    Tag::Rsqrt,
    Tag::Abs,
    Tag::Floor,
    Tag::Fract,
    Tag::Dot3,
    Tag::Cross3,
    Tag::Reflect3,
    Tag::Smoothstep,
    Tag::UnaryMath,
    Tag::SinCos,
    Tag::BinaryMath,
    Tag::Lt,
    Tag::Le,
    Tag::Gt,
    Tag::Ge,
    Tag::Eq,
    Tag::Ne,
    Tag::VecMov,
    Tag::VecBin,
    Tag::VecBinS,
    Tag::VecUn,
    Tag::VecFmaddS,
    Tag::VecFmadd,
    Tag::VecFmsubS,
    Tag::VecMixS,
    Tag::VecClampS,
    Tag::IntBin,
    Tag::IntUn,
];

#[inline(always)]
pub(super) fn span_tag_supported(tag: u8) -> bool {
    SPAN_TAGS.contains(&tag)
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
    let raw = encode_all(ops)?;
    if raw.iter().any(needs_wide) || !spans_supported(&raw) {
        return None;
    }
    Some(fuse_ops(&raw)?.into_boxed_slice())
}
