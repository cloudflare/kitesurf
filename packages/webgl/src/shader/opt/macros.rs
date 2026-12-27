// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Operand visitor macros shared across optimizer passes.

/// Read operands of an op as single registers (`$one!`) and contiguous ranges (`$range!`).
macro_rules! op_reads {
    ($op:expr, $one:ident, $range:ident) => {
        match *$op {
            Op::StoreOutput { src, .. }
            | Op::Mov { src, .. }
            | Op::Neg { src, .. }
            | Op::Not { src, .. }
            | Op::Sin { src, .. }
            | Op::Cos { src, .. }
            | Op::SinCos { src, .. }
            | Op::Tan { src, .. }
            | Op::Asin { src, .. }
            | Op::Acos { src, .. }
            | Op::Atan { src, .. }
            | Op::Sinh { src, .. }
            | Op::Cosh { src, .. }
            | Op::Tanh { src, .. }
            | Op::Sqrt { src, .. }
            | Op::Rsqrt { src, .. }
            | Op::Abs { src, .. }
            | Op::Floor { src, .. }
            | Op::Fract { src, .. }
            | Op::Exp { src, .. }
            | Op::Exp2 { src, .. }
            | Op::Log { src, .. }
            | Op::Log2 { src, .. }
            | Op::Sign { src, .. }
            | Op::Trunc { src, .. }
            | Op::Ceil { src, .. }
            | Op::Round { src, .. }
            | Op::DfDx { src, .. }
            | Op::DfDy { src, .. }
            | Op::Fwidth { src, .. }
            | Op::MaskedMov { src, .. }
            | Op::BitCast { src, .. }
            | Op::IntUn { src, .. } => $one!(src),
            Op::IntBin { a, b, .. }
            | Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. }
            | Op::Mod { a, b, .. }
            | Op::FloorMod { a, b, .. }
            | Op::BitBin { a, b, .. }
            | Op::Lt { a, b, .. }
            | Op::Le { a, b, .. }
            | Op::Gt { a, b, .. }
            | Op::Ge { a, b, .. }
            | Op::Eq { a, b, .. }
            | Op::Ne { a, b, .. }
            | Op::And { a, b, .. }
            | Op::Or { a, b, .. }
            | Op::Min { a, b, .. }
            | Op::Max { a, b, .. }
            | Op::Pow { a, b, .. }
            | Op::Atan2 { y: a, x: b, .. }
            | Op::MaskedAdd { a, b, .. }
            | Op::MaskedSub { a, b, .. }
            | Op::MaskedMul { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::IfCmp { a, b, .. } => {
                $one!(a);
                $one!(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::ExitIfCmp { a, b, flag: c, .. } => {
                $one!(a);
                $one!(b);
                $one!(c);
            }
            Op::ExitIf { cond, flag, .. } => {
                $one!(cond);
                $one!(flag);
            }
            Op::EndIfExit { flag, .. } => $one!(flag),
            Op::Select { cond, t, f: fv, .. } => {
                $one!(cond);
                $one!(t);
                $one!(fv);
            }
            Op::Dot3 { a, b, .. } | Op::Cross3 { a, b, .. } => {
                $range!(a, 3u32);
                $range!(b, 3u32);
            }
            Op::Reflect3 { i, n, .. } => {
                $range!(i, 3u32);
                $range!(n, 3u32);
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = u32::from(count);
                if flags & 0b100 != 0 {
                    for _ in 0..count {
                        $one!(x);
                    }
                } else {
                    $range!(x, n);
                }
                if flags & 0b1 != 0 {
                    for _ in 0..count {
                        $one!(e0);
                    }
                } else {
                    $range!(e0, n);
                }
                if flags & 0b10 != 0 {
                    for _ in 0..count {
                        $one!(e1);
                    }
                } else {
                    $range!(e1, n);
                }
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                count,
                ..
            } => {
                if score != u16::MAX {
                    $one!(score);
                    $range!(dst, 3u32);
                }
                $range!(dir, 3u32);
                $range!(base, u32::from(count).saturating_mul(3));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                $range!(dir, 3u32);
                $range!(base, u32::from(count).saturating_mul(3));
            }
            Op::Step { edge, x, .. } => {
                $one!(edge);
                $one!(x);
            }
            Op::MaskedClearIf { dst, cond } => {
                $one!(dst);
                $one!(cond);
            }
            Op::Norm3 { src, .. } => $range!(src, 3u32),
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => $range!(src, u32::from(count)),
            Op::VecFmaddS { count, a, s, c, .. }
            | Op::VecMaskedFmaddS { count, a, s, c, .. }
            | Op::VecFmsubS { count, a, s, c, .. } => {
                $one!(s);
                $range!(a, u32::from(count));
                $range!(c, u32::from(count));
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
                $range!(c, u32::from(count));
            }
            Op::VecSelect {
                count,
                cond,
                t,
                f: fv,
                ..
            } => {
                $one!(cond);
                $range!(t, u32::from(count));
                $range!(fv, u32::from(count));
            }
            Op::VecBinS { count, a, s, .. } => {
                $one!(s);
                $range!(a, u32::from(count));
            }
            Op::VecBin { count, a, b, .. } => {
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
            }
            Op::VecStoreOutput { src, count, .. } => $range!(src, u32::from(count)),
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => $one!(cond),
            Op::LoadUniformIndexed { idx, .. } => $one!(idx),
            Op::StoreRegIndexed {
                idx,
                src,
                base,
                stride,
                len,
            } => {
                $one!(idx);
                $one!(src);
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::LoadRegIndexed {
                idx,
                base,
                stride,
                len,
                ..
            } => {
                $one!(idx);
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::Sample2D { u, v, .. } => {
                $one!(u);
                $one!(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                $one!(u);
                $one!(v);
                $one!(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                $one!(x);
                $one!(y);
                $one!(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                $one!(x);
                $one!(y);
                $one!(lod);
            }
            Op::TextureSize2D { lod, .. } => $one!(lod),
            Op::ReturnVec4 { src } => $range!(src, 4u32),
            Op::SampleCubeLod { dir, lod, .. } => {
                $range!(dir, 3u32);
                $one!(lod);
            }
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                $one!(u);
                $one!(v);
                $one!(ref_z);
            }
            Op::SampleCubeShadow { dir, ref_z, .. } => {
                $range!(dir, 3u32);
                $one!(ref_z);
            }
            Op::Sample2DArrayShadow { uvl, ref_z, .. } => {
                $range!(uvl, 3u32);
                $one!(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                $one!(u);
                $one!(v);
                $one!(layer);
            }
            Op::Sample2DArrayLod { uvl, lod, .. } => {
                $range!(uvl, 3u32);
                $one!(lod);
            }
            Op::Sample3D { u, v, w, .. } => {
                $one!(u);
                $one!(v);
                $one!(w);
            }
            Op::Sample3DLod { uvw, lod, .. } => {
                $range!(uvw, 3u32);
                $one!(lod);
            }
            Op::TexelFetch2DArray { xyl, lod, .. } => {
                $range!(xyl, 3u32);
                $one!(lod);
            }
            Op::TexelFetch3D { xyz, lod, .. } => {
                $range!(xyz, 3u32);
                $one!(lod);
            }
            Op::TextureSize3D { lod, .. } => $one!(lod),
            Op::BitUn { src, .. } => $one!(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                $one!(val);
                $one!(offset);
                $one!(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                $one!(base);
                $one!(insert);
                $one!(offset);
                $one!(bits);
            }
            Op::VecMixS { count, a, b, t, .. } => {
                $one!(t);
                $range!(a, u32::from(count));
                $range!(b, u32::from(count));
            }
            Op::VecClampS {
                count, src, lo, hi, ..
            } => {
                $one!(lo);
                $one!(hi);
                $range!(src, u32::from(count));
            }
            Op::UniformSpan { .. }
            | Op::LoadBuiltin { .. }
            | Op::LoadInput { .. }
            | Op::VecLoadInput { .. }
            | Op::LoadConst { .. }
            | Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    };
}

/// Written operands of an op as single registers (`$one!`) and contiguous ranges (`$range!`).
macro_rules! op_writes {
    ($op:expr, $one:ident, $range:ident) => {
        match *$op {
            Op::LoadBuiltin { dst, .. }
            | Op::LoadInput { dst, .. }
            | Op::LoadUniformIndexed { dst, .. }
            | Op::LoadRegIndexed { dst, .. }
            | Op::LoadConst { dst, .. }
            | Op::Mov { dst, .. }
            | Op::MaskedMov { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Mod { dst, .. }
            | Op::FloorMod { dst, .. }
            | Op::Neg { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::IntBin { dst, .. }
            | Op::IntUn { dst, .. }
            | Op::BitCast { dst, .. }
            | Op::Dot3 { dst, .. }
            | Op::Lt { dst, .. }
            | Op::Le { dst, .. }
            | Op::Gt { dst, .. }
            | Op::Ge { dst, .. }
            | Op::Eq { dst, .. }
            | Op::Ne { dst, .. }
            | Op::Step { dst, .. }
            | Op::And { dst, .. }
            | Op::Or { dst, .. }
            | Op::Not { dst, .. }
            | Op::Select { dst, .. }
            | Op::Sin { dst, .. }
            | Op::Cos { dst, .. }
            | Op::Tan { dst, .. }
            | Op::Asin { dst, .. }
            | Op::Acos { dst, .. }
            | Op::Atan { dst, .. }
            | Op::Sinh { dst, .. }
            | Op::Cosh { dst, .. }
            | Op::Tanh { dst, .. }
            | Op::Sqrt { dst, .. }
            | Op::Rsqrt { dst, .. }
            | Op::Abs { dst, .. }
            | Op::Floor { dst, .. }
            | Op::Fract { dst, .. }
            | Op::Exp { dst, .. }
            | Op::Exp2 { dst, .. }
            | Op::Log { dst, .. }
            | Op::Log2 { dst, .. }
            | Op::Sign { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Round { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::DfDx { dst, .. }
            | Op::DfDy { dst, .. }
            | Op::Fwidth { dst, .. }
            | Op::MaskedAdd { dst, .. }
            | Op::MaskedSub { dst, .. }
            | Op::MaskedMul { dst, .. }
            | Op::MaskedMulAdd { dst, .. }
            | Op::MaskedClearIf { dst, .. }
            | Op::ReduceDot3 { dst, .. }
            | Op::BitUn { dst, .. }
            | Op::BitfieldExtract { dst, .. }
            | Op::BitfieldInsert { dst, .. }
            | Op::ExitIf { flag: dst, .. }
            | Op::ExitIfCmp { flag: dst, .. }
            | Op::EndIfExit { flag: dst, .. } => $one!(dst),
            Op::SinCos {
                dst_sin, dst_cos, ..
            } => {
                $one!(dst_sin);
                $one!(dst_cos);
            }
            Op::Cross3 { dst, .. }
            | Op::Norm3 { dst, .. }
            | Op::Reflect3 { dst, .. }
            | Op::ArgDot3 { dst, .. } => $range!(dst, 3u32),
            Op::Smoothstep { dst, count, .. } => $range!(dst, u32::from(count)),
            Op::VecMov { count, dst, .. }
            | Op::VecLoadInput { count, dst, .. }
            | Op::VecMaskedMov { count, dst, .. }
            | Op::VecBin { count, dst, .. }
            | Op::VecBinS { count, dst, .. }
            | Op::VecUn { count, dst, .. }
            | Op::VecFmaddS { count, dst, .. }
            | Op::VecMaskedFmaddS { count, dst, .. }
            | Op::VecFmadd { count, dst, .. }
            | Op::VecFmsubS { count, dst, .. }
            | Op::VecSelect { count, dst, .. }
            | Op::VecMixS { count, dst, .. }
            | Op::VecClampS { count, dst, .. } => $range!(dst, u32::from(count)),
            Op::Sample2D { dst, .. }
            | Op::Sample2DLod { dst, .. }
            | Op::SampleCube { dst, .. }
            | Op::TexelFetch2D { dst, .. }
            | Op::SampleCubeLod { dst, .. }
            | Op::Sample2DArray { dst, .. }
            | Op::Sample2DArrayLod { dst, .. }
            | Op::Sample3D { dst, .. }
            | Op::Sample3DLod { dst, .. }
            | Op::TexelFetch2DArray { dst, .. }
            | Op::TexelFetch3D { dst, .. } => $range!(dst, 4u32),
            Op::Sample2DShadow { dst, .. }
            | Op::SampleCubeShadow { dst, .. }
            | Op::Sample2DArrayShadow { dst, .. } => $one!(dst),
            Op::TextureSize2D { dst, .. } => $range!(dst, 2u32),
            Op::TextureSize3D { dst, .. } => $range!(dst, 3u32),
            Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                $range!(base, u32::from(len).saturating_mul(u32::from(stride)));
            }
            Op::StoreOutput { .. }
            | Op::VecStoreOutput { .. }
            | Op::Jump { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard
            | Op::UniformSpan { .. }
            | Op::ReturnVec4 { .. } => {}
        }
    };
}
