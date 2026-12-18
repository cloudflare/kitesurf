// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Op inspection visitors, control-flow helpers, reference adjacency, and bounds verification.

use super::*;

impl Op {
    /// Jump target of a control-flow op, if it has one.
    pub(super) fn jump_target(&self) -> Option<u32> {
        match *self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => Some(target),
            _ => None,
        }
    }

    pub(super) fn remap_target(&mut self, remap: &[u32]) {
        match self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => {
                if let Some(mapped) = remap.get(*target as usize) {
                    *target = *mapped;
                }
            }
            _ => {}
        }
    }

    /// Ends a straight-line block: control flow, a mask pop, or a lane retirement.
    pub(super) fn is_control(&self) -> bool {
        matches!(
            self,
            Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
                | Op::ReturnVec4 { .. }
        )
    }

    /// Texture sampling and fetch ops, which `is_reorder_barrier` keeps in place.
    pub(super) fn is_sampler(&self) -> bool {
        matches!(
            self,
            Op::Sample2D { .. }
                | Op::Sample2DLod { .. }
                | Op::SampleCube { .. }
                | Op::TexelFetch2D { .. }
                | Op::SampleCubeLod { .. }
                | Op::Sample2DShadow { .. }
                | Op::SampleCubeShadow { .. }
                | Op::Sample2DArrayShadow { .. }
                | Op::Sample2DArray { .. }
                | Op::Sample2DArrayLod { .. }
                | Op::Sample3D { .. }
                | Op::Sample3DLod { .. }
                | Op::TexelFetch2DArray { .. }
                | Op::TexelFetch3D { .. }
        )
    }

    /// Sampler unit an op reads, if it performs a texture lookup or size query.
    pub(crate) fn sampler_slot(&self) -> Option<u8> {
        match *self {
            Op::Sample2D { sampler, .. }
            | Op::Sample2DLod { sampler, .. }
            | Op::SampleCube { sampler, .. }
            | Op::TexelFetch2D { sampler, .. }
            | Op::TextureSize2D { sampler, .. }
            | Op::SampleCubeLod { sampler, .. }
            | Op::Sample2DShadow { sampler, .. }
            | Op::SampleCubeShadow { sampler, .. }
            | Op::Sample2DArrayShadow { sampler, .. }
            | Op::Sample2DArray { sampler, .. }
            | Op::Sample2DArrayLod { sampler, .. }
            | Op::Sample3D { sampler, .. }
            | Op::Sample3DLod { sampler, .. }
            | Op::TexelFetch2DArray { sampler, .. }
            | Op::TexelFetch3D { sampler, .. }
            | Op::TextureSize3D { sampler, .. } => Some(sampler),
            _ => None,
        }
    }

    /// Ops that must survive dead-op elimination even when their writes are unread.
    pub(super) fn is_root(&self) -> bool {
        matches!(
            self,
            Op::StoreOutput { .. }
                | Op::VecStoreOutput { .. }
                | Op::StoreRegIndexed { .. }
                | Op::Discard
                | Op::ReturnVec4 { .. }
                | Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
        )
    }

    /// Root ops that also write a register, so liveness can test a writer without a control-flow
    /// scan: every other root op reports `writes_any == false` and seeds on that path already.
    pub(super) fn is_writing_root(&self) -> bool {
        matches!(
            self,
            Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// True when this op reads a register in `base..base + len`.
    pub(super) fn reads_in_range(&self, base: u16, len: u32) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= in_query($r, base, len)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= span_hits_query($b, $n, base, len)
            };
        }
        op_reads!(self, one, range);
        hit
    }

    /// True when this op reads register `r`.
    pub(super) fn reads_reg(&self, reg: u16) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= $r == reg
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= lane_has(reg, $b, $n)
            };
        }
        op_reads!(self, one, range);
        hit
    }

    /// True when this op writes a register in `base..base + len`.
    pub(super) fn writes_in_range(&self, base: u16, len: u32) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= in_query($r, base, len)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= span_hits_query($b, $n, base, len)
            };
        }
        op_writes!(self, one, range);
        hit
    }

    /// True when this op writes register `r`.
    pub(super) fn writes_reg(&self, reg: u16) -> bool {
        let mut hit = false;
        macro_rules! one {
            ($r:expr) => {
                hit |= $r == reg
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                hit |= lane_has(reg, $b, $n)
            };
        }
        op_writes!(self, one, range);
        hit
    }

    /// Largest `register + 1` this op reads, or zero when it reads none.
    pub(super) fn max_read_end(&self) -> usize {
        let mut max = 0usize;
        macro_rules! one {
            ($r:expr) => {
                max = max.max(usize::from($r) + 1)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                max = max.max(span_max_end($b, $n))
            };
        }
        op_reads!(self, one, range);
        max
    }

    /// Largest `register + 1` this op writes, or zero when it writes none.
    pub(super) fn max_write_end(&self) -> usize {
        let mut max = 0usize;
        macro_rules! one {
            ($r:expr) => {
                max = max.max(usize::from($r) + 1)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                max = max.max(span_max_end($b, $n))
            };
        }
        op_writes!(self, one, range);
        max
    }

    /// Marks every register this op reads in `flags`.
    pub(super) fn mark_reads_into(&self, flags: &mut [bool], value: bool) {
        macro_rules! one {
            ($r:expr) => {
                mark_reg(flags, $r, value)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                mark_span(flags, $b, $n, value)
            };
        }
        op_reads!(self, one, range);
    }

    /// Marks every register this op writes in `flags`.
    pub(super) fn mark_writes_into(&self, flags: &mut [bool], value: bool) {
        macro_rules! one {
            ($r:expr) => {
                mark_reg(flags, $r, value)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                mark_span(flags, $b, $n, value)
            };
        }
        op_writes!(self, one, range);
    }

    /// Counts every register this op reads in `counts`.
    pub(super) fn bump_reads_into(&self, counts: &mut [u32]) {
        macro_rules! one {
            ($r:expr) => {
                bump_reg(counts, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                bump_span(counts, $b, $n)
            };
        }
        op_reads!(self, one, range);
    }

    /// Counts every register this op writes in `counts`.
    pub(super) fn bump_writes_into(&self, counts: &mut [u32]) {
        macro_rules! one {
            ($r:expr) => {
                bump_reg(counts, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                bump_span(counts, $b, $n)
            };
        }
        op_writes!(self, one, range);
    }

    /// Appends every register this op reads to `out`, in lane order.
    pub(super) fn collect_reads(&self, out: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                out.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                push_span(out, $b, $n)
            };
        }
        op_reads!(self, one, range);
    }

    /// Appends every register this op writes to `out`, in lane order.
    pub(super) fn collect_writes(&self, out: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                out.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                push_span(out, $b, $n)
            };
        }
        op_writes!(self, one, range);
    }

    /// Records every read/write site of this op in the adjacency fill pass.
    pub(super) fn fill_sites<const WRITES: bool>(
        &self,
        cursor: &mut [u32],
        idx: &mut [u32],
        site: u32,
    ) {
        macro_rules! one {
            ($r:expr) => {
                fill_site(cursor, idx, $r, site)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    fill_site(cursor, idx, $b.wrapping_add(k as u16), site);
                }
            };
        }
        if WRITES {
            op_writes!(self, one, range);
        } else {
            op_reads!(self, one, range);
        }
    }

    /// Marks every register this op reads live and queues newly live registers.
    pub(super) fn mark_live_reads(&self, live: &mut [bool], queue: &mut Vec<u16>) {
        macro_rules! one {
            ($r:expr) => {
                mark_live_reg(live, queue, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    mark_live_reg(live, queue, $b.wrapping_add(k as u16));
                }
            };
        }
        op_reads!(self, one, range);
    }

    /// Marks every register this op writes tainted and queues newly tainted registers.
    pub(super) fn mark_tainted_writes(
        &self,
        tainted: &mut [bool],
        queue: &mut Vec<u16>,
        count: &mut usize,
    ) {
        macro_rules! one {
            ($r:expr) => {
                taint_reg(tainted, queue, count, $r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    taint_reg(tainted, queue, count, $b.wrapping_add(k as u16));
                }
            };
        }
        op_writes!(self, one, range);
    }

    /// True when every register this op reads is set in `flags`.
    pub(super) fn all_reads_in(&self, flags: &[bool]) -> bool {
        let mut all = true;
        macro_rules! one {
            ($r:expr) => {
                all &= flags.get($r as usize).copied().unwrap_or(false)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    let r = $b.wrapping_add(k as u16);
                    all &= flags.get(r as usize).copied().unwrap_or(false);
                }
            };
        }
        op_reads!(self, one, range);
        all
    }

    /// True when this op writes at least one register.
    pub(super) fn writes_any(&self) -> bool {
        !matches!(
            *self,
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
                | Op::ReturnVec4 { .. }
        )
    }

    pub(crate) fn for_each_read(&self, mut f: impl FnMut(u16)) {
        self.visit_reads(&mut f);
    }

    pub(super) fn visit_reads(&self, f: &mut impl FnMut(u16)) {
        match *self {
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
            | Op::IntUn { src, .. } => f(src),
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
                f(a);
                f(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. }
            | Op::ExitIfCmp { a, b, flag: c, .. } => {
                f(a);
                f(b);
                f(c);
            }
            Op::ExitIf { cond, flag, .. } => {
                f(cond);
                f(flag);
            }
            Op::EndIfExit { flag, .. } => f(flag),
            Op::Select { cond, t, f: fv, .. } => {
                f(cond);
                f(t);
                f(fv);
            }
            Op::Dot3 { a, b, .. } | Op::Cross3 { a, b, .. } => {
                for k in 0..3u16 {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::Reflect3 { i, n, .. } => {
                for k in 0..3u16 {
                    f(i.wrapping_add(k));
                    f(n.wrapping_add(k));
                }
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                for k in 0..u16::from(count) {
                    for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                        f(if flags & bit != 0 {
                            base
                        } else {
                            base.wrapping_add(k)
                        });
                    }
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
                    f(score);
                    for k in 0..3u16 {
                        f(dst.wrapping_add(k));
                    }
                }
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                for k in 0..u16::from(count).saturating_mul(3) {
                    f(base.wrapping_add(k));
                }
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                for k in 0..u16::from(count).saturating_mul(3) {
                    f(base.wrapping_add(k));
                }
            }
            Op::Step { edge, x, .. } => {
                f(edge);
                f(x);
            }
            Op::MaskedClearIf { dst, cond } => {
                f(dst);
                f(cond);
            }
            Op::Norm3 { src, .. } => {
                for k in 0..3u16 {
                    f(src.wrapping_add(k));
                }
            }
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => {
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::VecFmaddS { count, a, s, c, .. }
            | Op::VecMaskedFmaddS { count, a, s, c, .. }
            | Op::VecFmsubS { count, a, s, c, .. } => {
                f(s);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(c.wrapping_add(k));
                }
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                    f(c.wrapping_add(k));
                }
            }
            Op::VecSelect {
                count,
                cond,
                t,
                f: fv,
                ..
            } => {
                f(cond);
                for k in 0..u16::from(count) {
                    f(t.wrapping_add(k));
                    f(fv.wrapping_add(k));
                }
            }
            Op::VecBinS { count, a, s, .. } => {
                f(s);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                }
            }
            Op::VecBin { count, a, b, .. } => {
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::VecStoreOutput { src, count, .. } => {
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => f(cond),
            Op::LoadUniformIndexed { idx, .. } => f(idx),
            Op::StoreRegIndexed {
                idx,
                src,
                base,
                stride,
                len,
            } => {
                f(idx);
                f(src);
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    f(base.wrapping_add(k as u16));
                }
            }
            Op::LoadRegIndexed {
                idx,
                base,
                stride,
                len,
                ..
            } => {
                f(idx);
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    f(base.wrapping_add(k as u16));
                }
            }
            Op::Sample2D { u, v, .. } => {
                f(u);
                f(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                f(u);
                f(v);
                f(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                f(x);
                f(y);
                f(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                f(x);
                f(y);
                f(lod);
            }
            Op::TextureSize2D { lod, .. } => f(lod),
            Op::ReturnVec4 { src } => {
                for k in 0..4u16 {
                    f(src.wrapping_add(k));
                }
            }
            Op::SampleCubeLod { dir, lod, .. } => {
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                f(lod);
            }
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                f(u);
                f(v);
                f(ref_z);
            }
            Op::SampleCubeShadow { dir, ref_z, .. } => {
                for k in 0..3u16 {
                    f(dir.wrapping_add(k));
                }
                f(ref_z);
            }
            Op::Sample2DArrayShadow { uvl, ref_z, .. } => {
                for k in 0..3u16 {
                    f(uvl.wrapping_add(k));
                }
                f(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                f(u);
                f(v);
                f(layer);
            }
            Op::Sample2DArrayLod { uvl, lod, .. } => {
                for k in 0..3u16 {
                    f(uvl.wrapping_add(k));
                }
                f(lod);
            }
            Op::Sample3D { u, v, w, .. } => {
                f(u);
                f(v);
                f(w);
            }
            Op::Sample3DLod { uvw, lod, .. } => {
                for k in 0..3u16 {
                    f(uvw.wrapping_add(k));
                }
                f(lod);
            }
            Op::TexelFetch2DArray { xyl, lod, .. } => {
                for k in 0..3u16 {
                    f(xyl.wrapping_add(k));
                }
                f(lod);
            }
            Op::TexelFetch3D { xyz, lod, .. } => {
                for k in 0..3u16 {
                    f(xyz.wrapping_add(k));
                }
                f(lod);
            }
            Op::TextureSize3D { lod, .. } => f(lod),
            Op::BitUn { src, .. } => f(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                f(val);
                f(offset);
                f(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                f(base);
                f(insert);
                f(offset);
                f(bits);
            }
            Op::VecMixS { count, a, b, t, .. } => {
                f(t);
                for k in 0..u16::from(count) {
                    f(a.wrapping_add(k));
                    f(b.wrapping_add(k));
                }
            }
            Op::VecClampS {
                count, src, lo, hi, ..
            } => {
                f(lo);
                f(hi);
                for k in 0..u16::from(count) {
                    f(src.wrapping_add(k));
                }
            }
            Op::UniformSpan { .. } => {}
            Op::LoadBuiltin { .. }
            | Op::LoadInput { .. }
            | Op::VecLoadInput { .. }
            | Op::LoadConst { .. }
            | Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    }

    /// Visits every register this op writes (masked writes included).
    pub(crate) fn for_each_write(&self, mut f: impl FnMut(u16)) {
        self.visit_writes(&mut f);
    }

    pub(super) fn visit_writes(&self, f: &mut impl FnMut(u16)) {
        match *self {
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
            | Op::EndIfExit { flag: dst, .. } => f(dst),
            Op::SinCos {
                dst_sin, dst_cos, ..
            } => {
                f(dst_sin);
                f(dst_cos);
            }
            Op::Cross3 { dst, .. } | Op::Norm3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Reflect3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Smoothstep { dst, count, .. } => {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::ArgDot3 { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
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
            | Op::VecClampS { count, dst, .. } => {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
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
            | Op::TexelFetch3D { dst, .. } => {
                for k in 0..4u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::Sample2DShadow { dst, .. }
            | Op::SampleCubeShadow { dst, .. }
            | Op::Sample2DArrayShadow { dst, .. } => f(dst),
            Op::TextureSize2D { dst, .. } => {
                f(dst);
                f(dst.wrapping_add(1));
            }
            Op::TextureSize3D { dst, .. } => {
                for k in 0..3u16 {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(dst.wrapping_add(k));
                }
            }
            Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                for k in 0..(len as usize).saturating_mul(stride as usize) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(base.wrapping_add(k as u16));
                }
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
    }

    /// Visits operands that name one register (never the base of a contiguous range), returning
    /// whether a map rewrote one.
    pub(super) fn for_each_scalar_read_mut(&mut self, f: &mut ScalarReadState<'_>) -> bool {
        f.changed = false;
        self.visit_scalar_reads_mut(f);
        f.changed
    }

    #[inline(never)]
    pub(super) fn visit_scalar_reads_mut(&mut self, f: &mut ScalarReadState<'_>) {
        match self {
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
            | Op::IntUn { src, .. } => f.map(src),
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
                f.map(a);
                f.map(b);
            }
            Op::MulAdd { a, b, c, .. }
            | Op::MaskedMulAdd { a, b, c, .. }
            | Op::Clamp {
                x: a, lo: b, hi: c, ..
            }
            | Op::LoopLtAnd { a, b, flag: c, .. } => {
                f.map(a);
                f.map(b);
                f.map(c);
            }
            // `flag` is read-modify-write on the exit gates: rewriting the read would retarget
            // the write, turning a loop's re-arm into a write to the copied constant.
            Op::ExitIfCmp { a, b, .. } => {
                f.map(a);
                f.map(b);
            }
            Op::ExitIf { cond, .. } => f.map(cond),
            Op::EndIfExit { .. } => {}
            Op::Select { cond, t, f: fv, .. } => {
                f.map(cond);
                f.map(t);
                f.map(fv);
            }
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => f.map(cond),
            Op::LoadUniformIndexed { idx, .. } | Op::LoadRegIndexed { idx, .. } => f.map(idx),
            Op::StoreRegIndexed { idx, src, .. } => {
                f.map(idx);
                f.map(src);
            }
            Op::Sample2D { u, v, .. } => {
                f.map(u);
                f.map(v);
            }
            Op::Sample2DLod { u, v, lod, .. } => {
                f.map(u);
                f.map(v);
                f.map(lod);
            }
            Op::SampleCube { x, y, z, .. } => {
                f.map(x);
                f.map(y);
                f.map(z);
            }
            Op::TexelFetch2D { x, y, lod, .. } => {
                f.map(x);
                f.map(y);
                f.map(lod);
            }
            Op::TextureSize2D { lod, .. } => f.map(lod),
            Op::SampleCubeLod { lod, .. } => f.map(lod),
            Op::Sample2DShadow { u, v, ref_z, .. } => {
                f.map(u);
                f.map(v);
                f.map(ref_z);
            }
            Op::SampleCubeShadow { ref_z, .. } | Op::Sample2DArrayShadow { ref_z, .. } => {
                f.map(ref_z);
            }
            Op::Sample2DArray { u, v, layer, .. } => {
                f.map(u);
                f.map(v);
                f.map(layer);
            }
            Op::Sample2DArrayLod { lod, .. } => f.map(lod),
            Op::Sample3D { u, v, w, .. } => {
                f.map(u);
                f.map(v);
                f.map(w);
            }
            Op::Sample3DLod { lod, .. } => f.map(lod),
            Op::TexelFetch2DArray { lod, .. } => f.map(lod),
            Op::TexelFetch3D { lod, .. } => f.map(lod),
            Op::TextureSize3D { lod, .. } => f.map(lod),
            Op::BitUn { src, .. } => f.map(src),
            Op::BitfieldExtract {
                val, offset, bits, ..
            } => {
                f.map(val);
                f.map(offset);
                f.map(bits);
            }
            Op::BitfieldInsert {
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                f.map(base);
                f.map(insert);
                f.map(offset);
                f.map(bits);
            }
            Op::VecMixS { t, .. } => f.map(t),
            Op::Smoothstep {
                x, e0, e1, flags, ..
            } => {
                for (r, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    if *flags & bit != 0 {
                        f.map(r);
                    }
                }
            }
            Op::VecClampS { lo, hi, .. } => {
                f.map(lo);
                f.map(hi);
            }
            Op::VecBinS { s, .. }
            | Op::VecFmaddS { s, .. }
            | Op::VecMaskedFmaddS { s, .. }
            | Op::VecFmsubS { s, .. } => f.map(s),
            Op::VecSelect { cond, .. } => f.map(cond),
            Op::ArgDot3 { score, .. } => {
                if *score != u16::MAX {
                    f.map(score);
                }
            }
            Op::Step { edge, x, .. } => {
                f.map(edge);
                f.map(x);
            }
            Op::MaskedClearIf { cond, .. } => f.map(cond),
            _ => {}
        }
    }

    /// Visits each multi-register operand as `(base, len)`.
    pub(super) fn for_each_range(&self, mut f: impl FnMut(u16, usize)) {
        self.visit_ranges(&mut f);
    }

    #[inline(never)]
    pub(super) fn visit_ranges(&self, f: &mut dyn FnMut(u16, usize)) {
        match *self {
            Op::Dot3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                count,
                score,
                ..
            } => {
                if score != u16::MAX {
                    f(dst, 3);
                }
                f(dir, 3);
                f(base, 3 * usize::from(count));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(count));
            }
            Op::Cross3 { dst, a, b } => {
                f(dst, 3);
                f(a, 3);
                f(b, 3);
            }
            Op::Norm3 { dst, src } => {
                f(dst, 3);
                f(src, 3);
            }
            Op::Reflect3 { dst, i, n } => {
                f(dst, 3);
                f(i, 3);
                f(n, 3);
            }
            Op::Smoothstep {
                dst,
                x,
                e0,
                e1,
                count,
                flags,
            } => {
                let n = usize::from(count);
                f(dst, n);
                for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    f(base, if flags & bit != 0 { 1 } else { n });
                }
            }
            Op::VecMov { count, dst, src }
            | Op::VecMaskedMov { count, dst, src }
            | Op::VecUn {
                count, dst, src, ..
            } => {
                f(dst, usize::from(count));
                f(src, usize::from(count));
            }
            Op::VecFmaddS {
                count, dst, a, c, ..
            }
            | Op::VecMaskedFmaddS {
                count, dst, a, c, ..
            }
            | Op::VecFmsubS {
                count, dst, a, c, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(c, usize::from(count));
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
                f(c, usize::from(count));
            }
            Op::VecSelect {
                count,
                dst,
                t,
                f: fv,
                ..
            } => {
                f(dst, usize::from(count));
                f(t, usize::from(count));
                f(fv, usize::from(count));
            }
            Op::VecBinS { count, dst, a, .. } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
            }
            Op::VecBin {
                count, dst, a, b, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
            }
            Op::VecLoadInput { count, dst, .. } => f(dst, usize::from(count)),
            Op::VecStoreOutput { count, src, .. } => f(src, usize::from(count)),
            Op::Sample2D { dst, .. }
            | Op::Sample2DLod { dst, .. }
            | Op::SampleCube { dst, .. }
            | Op::TexelFetch2D { dst, .. }
            | Op::Sample2DArray { dst, .. }
            | Op::Sample3D { dst, .. } => f(dst, 4),
            Op::SampleCubeLod { dst, dir, .. } => {
                f(dst, 4);
                f(dir, 3);
            }
            Op::Sample2DArrayLod { dst, uvl, .. } => {
                f(dst, 4);
                f(uvl, 3);
            }
            Op::Sample3DLod { dst, uvw, .. } => {
                f(dst, 4);
                f(uvw, 3);
            }
            Op::TexelFetch2DArray { dst, xyl, .. } => {
                f(dst, 4);
                f(xyl, 3);
            }
            Op::TexelFetch3D { dst, xyz, .. } => {
                f(dst, 4);
                f(xyz, 3);
            }
            Op::Sample2DShadow { dst, .. } => f(dst, 1),
            Op::SampleCubeShadow { dst, dir, .. } => {
                f(dst, 1);
                f(dir, 3);
            }
            Op::Sample2DArrayShadow { dst, uvl, .. } => {
                f(dst, 1);
                f(uvl, 3);
            }
            Op::TextureSize2D { dst, .. } => f(dst, 2),
            Op::TextureSize3D { dst, .. } => f(dst, 3),
            Op::VecMixS {
                count, dst, a, b, ..
            } => {
                f(dst, usize::from(count));
                f(a, usize::from(count));
                f(b, usize::from(count));
            }
            Op::VecClampS {
                count, dst, src, ..
            } => {
                f(dst, usize::from(count));
                f(src, usize::from(count));
            }
            Op::ReturnVec4 { src } => f(src, 4),
            Op::LoadRegIndexed {
                base, stride, len, ..
            }
            | Op::StoreRegIndexed {
                base, stride, len, ..
            } => {
                let size = (len as usize).saturating_mul(stride as usize);
                if size > 0 {
                    f(base, size);
                }
            }
            _ => {}
        }
    }

    /// Visits each multi-register operand that is only read, as `(&mut base, len)`.
    pub(super) fn for_each_read_range_mut(&mut self, mut f: impl FnMut(&mut u16, usize)) {
        self.visit_read_ranges_mut(&mut f);
    }

    #[inline(never)]
    pub(super) fn visit_read_ranges_mut(&mut self, f: &mut dyn FnMut(&mut u16, usize)) {
        match self {
            Op::Dot3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::ArgDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(*count));
            }
            Op::ReduceDot3 {
                dir, base, count, ..
            } => {
                f(dir, 3);
                f(base, 3 * usize::from(*count));
            }
            Op::Cross3 { a, b, .. } => {
                f(a, 3);
                f(b, 3);
            }
            Op::Norm3 { src, .. } => f(src, 3),
            Op::Reflect3 { i, n, .. } => {
                f(i, 3);
                f(n, 3);
            }
            Op::Smoothstep {
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = usize::from(*count);
                for (base, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    f(base, if *flags & bit != 0 { 1 } else { n });
                }
            }
            Op::VecMov { count, src, .. }
            | Op::VecMaskedMov { count, src, .. }
            | Op::VecUn { count, src, .. } => f(src, usize::from(*count)),
            Op::VecBinS { count, a, .. } => f(a, usize::from(*count)),
            Op::VecBin { count, a, b, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
            }
            Op::VecFmaddS { count, a, c, .. }
            | Op::VecMaskedFmaddS { count, a, c, .. }
            | Op::VecFmsubS { count, a, c, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(c, n);
            }
            Op::VecFmadd { count, a, b, c, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
                f(c, n);
            }
            Op::VecSelect {
                count, t, f: fv, ..
            } => {
                let n = usize::from(*count);
                f(t, n);
                f(fv, n);
            }
            Op::VecStoreOutput { count, src, .. } => f(src, usize::from(*count)),
            Op::ReturnVec4 { src } => f(src, 4),
            Op::SampleCubeLod { dir, .. } | Op::SampleCubeShadow { dir, .. } => f(dir, 3),
            Op::Sample2DArrayLod { uvl, .. } | Op::Sample2DArrayShadow { uvl, .. } => f(uvl, 3),
            Op::Sample3DLod { uvw, .. } => f(uvw, 3),
            Op::TexelFetch2DArray { xyl, .. } => f(xyl, 3),
            Op::TexelFetch3D { xyz, .. } => f(xyz, 3),
            Op::VecMixS { count, a, b, .. } => {
                let n = usize::from(*count);
                f(a, n);
                f(b, n);
            }
            Op::VecClampS { count, src, .. } => f(src, usize::from(*count)),
            _ => {}
        }
    }

    /// Replaces every register operand, including the base of a range, with `f(r)`.
    pub(super) fn map_regs(&mut self, f: impl Fn(u16) -> u16) {
        match self {
            Op::LoadBuiltin { dst, .. } | Op::LoadInput { dst, .. } => *dst = f(*dst),
            Op::VecLoadInput { dst, .. } => *dst = f(*dst),
            Op::VecStoreOutput { src, .. } => *src = f(*src),
            Op::LoadConst { dst, .. } => *dst = f(*dst),
            Op::LoadUniformIndexed { dst, idx, .. } => {
                *dst = f(*dst);
                *idx = f(*idx);
            }
            Op::LoadRegIndexed { dst, idx, base, .. } => {
                *dst = f(*dst);
                *idx = f(*idx);
                *base = f(*base);
            }
            Op::StoreRegIndexed { base, idx, src, .. } => {
                *base = f(*base);
                *idx = f(*idx);
                *src = f(*src);
            }
            Op::StoreOutput { src, .. } => *src = f(*src),
            Op::Mov { dst, src }
            | Op::Neg { dst, src }
            | Op::Norm3 { dst, src }
            | Op::VecMov { dst, src, .. }
            | Op::VecUn { dst, src, .. }
            | Op::Not { dst, src }
            | Op::Sin { dst, src }
            | Op::Cos { dst, src }
            | Op::Tan { dst, src }
            | Op::Asin { dst, src }
            | Op::Acos { dst, src }
            | Op::Atan { dst, src }
            | Op::Sinh { dst, src }
            | Op::Cosh { dst, src }
            | Op::Tanh { dst, src }
            | Op::Sqrt { dst, src }
            | Op::Rsqrt { dst, src }
            | Op::Abs { dst, src }
            | Op::Floor { dst, src }
            | Op::Fract { dst, src }
            | Op::Exp { dst, src }
            | Op::Exp2 { dst, src }
            | Op::Log { dst, src }
            | Op::Log2 { dst, src }
            | Op::Sign { dst, src }
            | Op::Trunc { dst, src }
            | Op::Ceil { dst, src }
            | Op::Round { dst, src }
            | Op::DfDx { dst, src }
            | Op::DfDy { dst, src }
            | Op::Fwidth { dst, src }
            | Op::MaskedMov { dst, src }
            | Op::BitCast { dst, src, .. }
            | Op::IntUn { dst, src, .. }
            | Op::VecMaskedMov { dst, src, .. } => {
                *dst = f(*dst);
                *src = f(*src);
            }
            Op::Add { dst, a, b }
            | Op::Sub { dst, a, b }
            | Op::Mul { dst, a, b }
            | Op::Div { dst, a, b }
            | Op::Mod { dst, a, b }
            | Op::Dot3 { dst, a, b }
            | Op::Cross3 { dst, a, b }
            | Op::VecBin { dst, a, b, .. }
            | Op::BitBin { dst, a, b, .. }
            | Op::IntBin { dst, a, b, .. }
            | Op::Lt { dst, a, b }
            | Op::Le { dst, a, b }
            | Op::Gt { dst, a, b }
            | Op::Ge { dst, a, b }
            | Op::Eq { dst, a, b }
            | Op::Ne { dst, a, b }
            | Op::And { dst, a, b }
            | Op::Or { dst, a, b }
            | Op::Min { dst, a, b }
            | Op::Max { dst, a, b }
            | Op::Pow { dst, a, b }
            | Op::Atan2 { dst, y: a, x: b }
            | Op::FloorMod { dst, a, b }
            | Op::MaskedAdd { dst, a, b }
            | Op::MaskedSub { dst, a, b }
            | Op::MaskedMul { dst, a, b }
            | Op::VecBinS { dst, a, s: b, .. }
            | Op::Step { dst, edge: a, x: b } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                ..
            } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *base = f(*base);
                if *score != u16::MAX {
                    *score = f(*score);
                }
            }
            Op::ReduceDot3 { dst, dir, base, .. } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *base = f(*base);
            }
            Op::MaskedClearIf { dst, cond } => {
                *dst = f(*dst);
                *cond = f(*cond);
            }
            Op::MulAdd { dst, a, b, c }
            | Op::MaskedMulAdd { dst, a, b, c }
            | Op::Clamp {
                dst,
                x: a,
                lo: b,
                hi: c,
            }
            | Op::VecFmaddS {
                dst, a, s: b, c, ..
            }
            | Op::VecMaskedFmaddS {
                dst, a, s: b, c, ..
            }
            | Op::VecFmadd { dst, a, b, c, .. }
            | Op::VecFmsubS {
                dst, a, s: b, c, ..
            } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
            }
            Op::SinCos {
                dst_sin,
                dst_cos,
                src,
            } => {
                *dst_sin = f(*dst_sin);
                *dst_cos = f(*dst_cos);
                *src = f(*src);
            }
            Op::Select {
                dst,
                cond,
                t,
                f: fv,
            }
            | Op::VecSelect {
                dst,
                cond,
                t,
                f: fv,
                ..
            } => {
                *dst = f(*dst);
                *cond = f(*cond);
                *t = f(*t);
                *fv = f(*fv);
            }
            Op::Sample2D { dst, u, v, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
            }
            Op::Sample2DLod { dst, u, v, lod, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *lod = f(*lod);
            }
            Op::SampleCube { dst, x, y, z, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *y = f(*y);
                *z = f(*z);
            }
            Op::TexelFetch2D { dst, x, y, lod, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *y = f(*y);
                *lod = f(*lod);
            }
            Op::TextureSize2D { dst, lod, .. } => {
                *dst = f(*dst);
                *lod = f(*lod);
            }
            Op::SampleCubeLod { dst, dir, lod, .. } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *lod = f(*lod);
            }
            Op::Sample2DShadow {
                dst, u, v, ref_z, ..
            } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *ref_z = f(*ref_z);
            }
            Op::SampleCubeShadow {
                dst, dir, ref_z, ..
            } => {
                *dst = f(*dst);
                *dir = f(*dir);
                *ref_z = f(*ref_z);
            }
            Op::Sample2DArrayShadow {
                dst, uvl, ref_z, ..
            } => {
                *dst = f(*dst);
                *uvl = f(*uvl);
                *ref_z = f(*ref_z);
            }
            Op::Sample2DArray {
                dst, u, v, layer, ..
            } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *layer = f(*layer);
            }
            Op::Sample2DArrayLod { dst, uvl, lod, .. } => {
                *dst = f(*dst);
                *uvl = f(*uvl);
                *lod = f(*lod);
            }
            Op::Sample3D { dst, u, v, w, .. } => {
                *dst = f(*dst);
                *u = f(*u);
                *v = f(*v);
                *w = f(*w);
            }
            Op::Sample3DLod { dst, uvw, lod, .. } => {
                *dst = f(*dst);
                *uvw = f(*uvw);
                *lod = f(*lod);
            }
            Op::TexelFetch2DArray { dst, xyl, lod, .. } => {
                *dst = f(*dst);
                *xyl = f(*xyl);
                *lod = f(*lod);
            }
            Op::TexelFetch3D { dst, xyz, lod, .. } => {
                *dst = f(*dst);
                *xyz = f(*xyz);
                *lod = f(*lod);
            }
            Op::TextureSize3D { dst, lod, .. } => {
                *dst = f(*dst);
                *lod = f(*lod);
            }
            Op::BitUn { dst, src, .. } => {
                *dst = f(*dst);
                *src = f(*src);
            }
            Op::BitfieldExtract {
                dst,
                val,
                offset,
                bits,
                ..
            } => {
                *dst = f(*dst);
                *val = f(*val);
                *offset = f(*offset);
                *bits = f(*bits);
            }
            Op::BitfieldInsert {
                dst,
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                *dst = f(*dst);
                *base = f(*base);
                *insert = f(*insert);
                *offset = f(*offset);
                *bits = f(*bits);
            }
            Op::VecMixS { dst, a, b, t, .. } => {
                *dst = f(*dst);
                *a = f(*a);
                *b = f(*b);
                *t = f(*t);
            }
            Op::VecClampS {
                dst, src, lo, hi, ..
            } => {
                *dst = f(*dst);
                *src = f(*src);
                *lo = f(*lo);
                *hi = f(*hi);
            }
            Op::Smoothstep { dst, x, e0, e1, .. } => {
                *dst = f(*dst);
                *x = f(*x);
                *e0 = f(*e0);
                *e1 = f(*e1);
            }
            Op::Reflect3 { dst, i, n } => {
                *dst = f(*dst);
                *i = f(*i);
                *n = f(*n);
            }
            Op::UniformSpan { .. } => {}
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => *cond = f(*cond),
            Op::LoopLt { a, b, .. } | Op::IfCmp { a, b, .. } => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::LoopLtAnd { a, b, flag, .. } | Op::ExitIfCmp { a, b, flag, .. } => {
                *a = f(*a);
                *b = f(*b);
                *flag = f(*flag);
            }
            Op::ExitIf { cond, flag, .. } => {
                *cond = f(*cond);
                *flag = f(*flag);
            }
            Op::EndIfExit { flag, .. } => *flag = f(*flag),
            Op::ReturnVec4 { src } => *src = f(*src),
            Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    }

    /// False for masked writes and dynamic stores, which keep the inactive lanes' old values.
    pub(super) fn writes_all_lanes(&self) -> bool {
        !matches!(
            self,
            Op::MaskedMov { .. }
                | Op::MaskedAdd { .. }
                | Op::MaskedSub { .. }
                | Op::MaskedMul { .. }
                | Op::MaskedMulAdd { .. }
                | Op::MaskedClearIf { .. }
                | Op::VecMaskedMov { .. }
                | Op::VecMaskedFmaddS { .. }
                | Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// The op writing its result to `to` instead, if it is pure with a single destination.
    pub(super) fn retargeted(mut self, to: u16) -> Option<Op> {
        match &mut self {
            Op::Mov { dst, .. }
            | Op::Neg { dst, .. }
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
            | Op::FloorMod { dst, .. }
            | Op::Mod { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::IntBin { dst, .. }
            | Op::IntUn { dst, .. }
            | Op::Dot3 { dst, .. } => *dst = to,
            _ => return None,
        }
        Some(self)
    }

    /// The masked form of this op writing to `to`, if the VM has one.
    pub(super) fn masked_into(self, to: u16) -> Option<Op> {
        match self {
            Op::Add { a, b, .. } => Some(Op::MaskedAdd { dst: to, a, b }),
            Op::Sub { a, b, .. } => Some(Op::MaskedSub { dst: to, a, b }),
            Op::Mul { a, b, .. } => Some(Op::MaskedMul { dst: to, a, b }),
            Op::MulAdd { a, b, c, .. } => Some(Op::MaskedMulAdd { dst: to, a, b, c }),
            _ => None,
        }
    }

    /// Pure ALU with no loads, memory access, sampling, or derivatives.
    pub(super) fn is_pure_hoistable(&self) -> bool {
        matches!(
            self,
            Op::Mov { .. }
                | Op::Neg { .. }
                | Op::Not { .. }
                | Op::Sin { .. }
                | Op::Cos { .. }
                | Op::SinCos { .. }
                | Op::Tan { .. }
                | Op::Asin { .. }
                | Op::Acos { .. }
                | Op::Atan { .. }
                | Op::Sinh { .. }
                | Op::Cosh { .. }
                | Op::Tanh { .. }
                | Op::Sqrt { .. }
                | Op::Rsqrt { .. }
                | Op::Abs { .. }
                | Op::Floor { .. }
                | Op::Fract { .. }
                | Op::Exp { .. }
                | Op::Exp2 { .. }
                | Op::Log { .. }
                | Op::Log2 { .. }
                | Op::Sign { .. }
                | Op::Trunc { .. }
                | Op::Ceil { .. }
                | Op::Round { .. }
                | Op::FloorMod { .. }
                | Op::Mod { .. }
                | Op::BitBin { .. }
                | Op::IntBin { .. }
                | Op::IntUn { .. }
                | Op::Add { .. }
                | Op::Sub { .. }
                | Op::Mul { .. }
                | Op::MulAdd { .. }
                | Op::Div { .. }
                | Op::Min { .. }
                | Op::Max { .. }
                | Op::Clamp { .. }
                | Op::Pow { .. }
                | Op::Atan2 { .. }
                | Op::Dot3 { .. }
                | Op::Cross3 { .. }
                | Op::Norm3 { .. }
                | Op::Smoothstep { .. }
                | Op::Reflect3 { .. }
                | Op::Lt { .. }
                | Op::Le { .. }
                | Op::Gt { .. }
                | Op::Ge { .. }
                | Op::Eq { .. }
                | Op::Ne { .. }
                | Op::Step { .. }
                | Op::And { .. }
                | Op::Or { .. }
                | Op::Select { .. }
                | Op::BitUn { .. }
                | Op::BitfieldExtract { .. }
                | Op::BitfieldInsert { .. }
                | Op::VecMixS { .. }
                | Op::VecClampS { .. }
        )
    }
}

#[inline(never)]
pub(super) fn collect_jump_targets(ops: &[Op]) -> Vec<bool> {
    let mut targets = Vec::new();
    fill_jump_targets(ops, &mut targets);
    targets
}

/// Fills `targets` with one flag per op plus a trailing slot, for the ops a jump can enter.
#[inline(never)]
pub(super) fn fill_jump_targets(ops: &[Op], targets: &mut Vec<bool>) {
    targets.clear();
    targets.resize(ops.len() + 1, false);
    for op in ops {
        if let Some(t) = op.jump_target() {
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
        }
    }
}

/// Marks jump targets in `targets`, control ops in `control` and whether a copy op exists,
/// sizing each table lazily so a branch-free stream fills neither.
pub(super) fn scan_targets_and_control(
    ops: &[Op],
    targets: &mut Vec<bool>,
    control: &mut Vec<bool>,
) -> (bool, bool, bool) {
    targets.clear();
    control.clear();
    let mut has_targets = false;
    let mut has_control = false;
    let mut has_copy = false;
    for (i, op) in ops.iter().enumerate() {
        if !has_copy && matches!(op, Op::Mov { .. } | Op::VecMov { .. }) {
            has_copy = true;
        }
        if let Some(t) = op.jump_target() {
            if !has_targets {
                targets.resize(ops.len() + 1, false);
                has_targets = true;
            }
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        } else if matches!(op, Op::MaskPop | Op::ReturnVec4 { .. }) {
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        }
    }
    (has_targets, has_control, has_copy)
}

pub(super) fn remap_targets(ops: &mut [Op], remap: &[u32]) {
    for op in ops {
        op.remap_target(remap);
    }
}

/// Compressed per-register adjacency: `range(r)` is the op indices touching register `r`. One
/// instance is reused by every pass that needs it, so a compile does not allocate a fresh index
/// per `RegRefs` build (`dlmalloc` keeps freed wasm heap chunks live).
#[derive(Default)]
pub(super) struct Adjacency {
    pub(super) off: Vec<u32>,
    pub(super) idx: Vec<u32>,
    /// Fill cursor, the running copy of `off` the second pass writes through.
    pub(super) cursor: Vec<u32>,
}

impl Adjacency {
    /// One counting pass and one fill pass, specialized on direction so the per-op branch and
    /// unused operand table fold out of each build.
    #[inline(never)]
    pub(super) fn build<const WRITES: bool>(&mut self, ops: &[Op], num_regs: usize) {
        self.off.clear();
        self.off.resize(num_regs + 1, 0);
        {
            let off = &mut self.off[1..];
            for op in ops {
                if WRITES {
                    op.bump_writes_into(off);
                } else {
                    op.bump_reads_into(off);
                }
            }
        }
        for i in 0..num_regs {
            self.off[i + 1] += self.off[i];
        }
        let total = self.off.get(num_regs).copied().unwrap_or(0) as usize;
        self.idx.clear();
        self.idx.resize(total, 0);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.off);
        let cursor = &mut self.cursor;
        let idx = &mut self.idx;
        for (i, op) in ops.iter().enumerate() {
            op.fill_sites::<WRITES>(cursor, idx, i as u32);
        }
    }

    /// Op indices touching `r`, in program order.
    pub(super) fn range(&self, r: u16) -> &[u32] {
        let r = r as usize;
        match (self.off.get(r), self.off.get(r + 1)) {
            (Some(&lo), Some(&hi)) => self.idx.get(lo as usize..hi as usize).unwrap_or(&[]),
            _ => &[],
        }
    }
}

/// Per-register read and write sites, built in one linear pass so a pass can ask "who touches
/// this register" without rescanning the whole stream. Reused across passes.
#[derive(Default)]
pub(super) struct RegRefs {
    pub(super) reads: Adjacency,
    pub(super) writes: Adjacency,
    /// Whether each op writes any register, in range or not.
    pub(super) writes_any: Vec<bool>,
    /// Per-register writer chains `liveness` builds in one pass over the stream.
    pub(super) write_ops: Vec<u32>,
    pub(super) write_next: Vec<u32>,
    pub(super) write_head: Vec<u32>,
    /// Reused liveness scratch: live registers, kept ops, and the work queue.
    pub(super) live: Vec<bool>,
    pub(super) keep: Vec<bool>,
    pub(super) queue: Vec<u16>,
}

impl RegRefs {
    /// Writes-only index for the dead-op sweep, which asks only "who writes this register" and
    /// never consults the read side, so it skips both read passes.
    pub(super) fn rebuild_writes(&mut self, ops: &[Op], num_regs: usize) {
        self.writes.build::<true>(ops, num_regs);
    }

    pub(super) fn rebuild(&mut self, ops: &[Op], num_regs: usize) {
        self.rebuild_writes(ops, num_regs);
        self.reads.build::<false>(ops, num_regs);
    }

    /// Op indices reading `r`, in program order.
    pub(super) fn reads_of(&self, r: u16) -> &[u32] {
        self.reads.range(r)
    }

    /// Number of registers the index covers.
    pub(super) fn len(&self) -> usize {
        self.reads.off.len() - 1
    }

    /// Op indices writing `r`, in program order.
    pub(super) fn writes_of(&self, r: u16) -> &[u32] {
        self.writes.range(r)
    }

    /// True if any op outside `[lo, hi)` reads `r`.
    pub(super) fn read_outside(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        first > 0 || list.last().is_some_and(|&j| (j as usize) >= hi)
    }

    /// True if any op in `[lo, hi)` reads `r`.
    pub(super) fn read_within(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        list.get(first).is_some_and(|&j| (j as usize) < hi)
    }
}

#[inline(never)]
pub(super) fn count_reads(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = Vec::new();
    fill_read_counts(ops, num_regs, &mut counts);
    counts
}

/// Fills `counts` with one read count per register.
#[inline(never)]
pub(super) fn fill_read_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_reads_into(counts);
    }
}

#[inline(never)]
pub(super) fn count_writes(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = vec![0u32; num_regs];
    for op in ops {
        op.bump_writes_into(&mut counts);
    }
    counts
}

/// Fills `counts` with one write count per register.
#[inline(never)]
pub(super) fn fill_write_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_writes_into(counts);
    }
}

/// Straight-line block id per op: a new block starts at every jump target and after every
/// control op, so ops sharing an id always execute together.
pub(super) fn block_ids(ops: &[Op]) -> Vec<u32> {
    let targets = collect_jump_targets(ops);
    let mut ids = Vec::with_capacity(ops.len());
    let mut id = 0u32;
    for (i, op) in ops.iter().enumerate() {
        if targets[i] {
            id += 1;
        }
        ids.push(id);
        if op.is_control() {
            id += 1;
        }
    }
    ids
}

/// Drops ops where `keep` is false and retargets jumps to the next kept op.
pub(super) fn retain_ops(mut ops: Vec<Op>, keep: &[bool]) -> Vec<Op> {
    let len = ops.len();
    let mut out = 0usize;
    if ops.iter().any(|op| op.jump_target().is_some()) {
        let mut remap = vec![0u32; len + 1];
        for i in 0..len {
            remap[i] = out as u32;
            if keep[i] {
                let op = ops[i];
                ops[out] = op;
                out += 1;
            }
        }
        remap[len] = out as u32;
        ops.truncate(out);
        remap_targets(&mut ops, &remap);
        return ops;
    }
    for i in 0..len {
        if keep[i] {
            let op = ops[i];
            ops[out] = op;
            out += 1;
        }
    }
    ops.truncate(out);
    ops
}

/// Verifies every register index, jump target, and mask-stack depth in one pass.
#[inline(never)]
pub fn verify(shader: &CompiledShader) -> Result<(), String> {
    for (pc, op) in shader.setup_ops.iter().chain(&shader.ops).enumerate() {
        if let Op::LoadConst { idx, .. } = *op {
            if idx as usize >= shader.const_pool.len() {
                let len = shader.const_pool.len();
                return Err(format!("op {pc}: const_pool index {idx} >= {len}"));
            }
        }
    }
    verify_ops(&shader.setup_ops, shader.num_regs)?;
    verify_ops(&shader.ops, shader.num_regs)
}

pub(super) fn verify_ops(ops: &[Op], num_regs: usize) -> Result<(), String> {
    let limit = ops.len() as u32;
    let mut depth = 0usize;
    for (pc, op) in ops.iter().enumerate() {
        if let Op::UniformSpan { len } = *op {
            let end = pc + 1 + usize::from(len);
            if end > ops.len() {
                return Err(format!("op {pc}: uniform span past end {}", ops.len()));
            }
            if ops[pc + 1..end].iter().any(|inner| {
                inner.jump_target().is_some()
                    || matches!(
                        inner,
                        Op::MaskPop | Op::ReturnVec4 { .. } | Op::Discard | Op::UniformSpan { .. }
                    )
                    || !span_op_eligible(inner)
            }) {
                return Err(format!("op {pc}: uniform span holds a non-uniform op"));
            }
        }
        if let Some(t) = op.jump_target() {
            if t > limit {
                return Err(format!("op {pc}: jump target {t} past end {limit}"));
            }
            // Only `Jump` and `LoopEnd` carry a backward back edge; every other target is a
            // forward skip, so an optimizer bug cannot emit an uncounted backward branch.
            if t <= pc as u32 && !matches!(op, Op::Jump { .. } | Op::LoopEnd { .. }) {
                return Err(format!("op {pc}: backward jump target {t}"));
            }
        }
        let read_end = op.max_read_end();
        if read_end > num_regs {
            return Err(format!(
                "op {pc}: read register {} >= {num_regs}",
                read_end - 1
            ));
        }
        let write_end = op.max_write_end();
        if write_end > num_regs {
            return Err(format!(
                "op {pc}: write register {} >= {num_regs}",
                write_end - 1
            ));
        }
        let mut range_bad = None;
        op.for_each_range(|base, len| {
            if base as usize + len > num_regs && range_bad.is_none() {
                range_bad = Some(format!(
                    "op {pc}: range {base}..{} >= {num_regs}",
                    base as usize + len
                ));
            }
        });
        if let Some(e) = range_bad {
            return Err(e);
        }
        match op {
            Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. } => {
                depth += 1;
                if depth >= MASK_STACK_DEPTH {
                    return Err(format!(
                        "op {pc}: mask stack deeper than {}",
                        MASK_STACK_DEPTH - 1
                    ));
                }
            }
            Op::MaskPop | Op::LoopEnd { .. } => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("op {pc}: mask stack underflow"))?;
            }
            _ => {}
        }
    }
    Ok(())
}
