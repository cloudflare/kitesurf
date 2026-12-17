// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::ir::CmpOp;
use crate::texture::Fast2DUnit;

const CMP_LT: u8 = CmpOp::Lt as u8;
const CMP_LE: u8 = CmpOp::Le as u8;
const CMP_GT: u8 = CmpOp::Gt as u8;
const CMP_GE: u8 = CmpOp::Ge as u8;
const CMP_EQ: u8 = CmpOp::Eq as u8;

/// Converts a 16-lane mask into a 16-bit lane bitmask.
#[cfg(test)]
#[inline(always)]
pub(super) fn lane16_bits(v: Lane16) -> u16 {
    let mut bits = 0u16;
    for q in 0..4 {
        bits |= (v.0[q & 3].bitmask() as u16) << (q * 4);
    }
    bits
}

/// Cold fallback for a missing input or uniform slot; `eval_tape` rejects those tapes first,
/// so this stays out of line to keep the operand load sequences compact.
#[cold]
#[inline(never)]
fn missing_lane(src: u8, off: usize) -> Lane16 {
    Lane16::splat_f32(f32::from_bits((src as u32) ^ (off as u32)))
}

/// Cold quad fallback for a missing input or uniform slot in the per-quad resolver.
#[cold]
#[inline(never)]
fn missing_quad(src: u8, off: usize, q: usize) -> Lane4 {
    Lane4::splat_f32(f32::from_bits((src as u32) ^ (off as u32) ^ (q as u32)))
}

/// Resolves one operand lane from a temporary file of runtime length `mask + 1`.
#[inline(always)]
fn lane_at_slice(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    if src < 64 {
        return regs[((src as usize) + off) & mask];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .copied()
            .unwrap_or_else(|| missing_lane(src, off)),
        SRC_UNIFORM => uniforms
            .get((src as usize & 63) + off)
            .map(|&v| Lane16::splat_f32(v))
            .unwrap_or_else(|| missing_lane(src, off)),
        _ => Lane16::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Resolves one quad of an operand lane from a runtime-length temporary file.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane_at_q_slice(
    src: u8,
    off: usize,
    q: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane4 {
    if src < 64 {
        return regs[((src as usize) + off) & mask].0[q & 3];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .map_or_else(|| missing_quad(src, off, q), |v| v.0[q & 3]),
        SRC_UNIFORM => uniforms
            .get((src as usize & 63) + off)
            .map_or_else(|| missing_quad(src, off, q), |&v| Lane4::splat_f32(v)),
        _ => Lane4::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// A resolved single-lane operand: a borrowed lane register or one splatted scalar quad.
#[derive(Clone, Copy)]
enum LaneSrc<'a> {
    Lane(&'a Lane16),
    Splat(Lane4),
}

/// Resolves one operand lane without copying a whole `Lane16` through the shadow stack.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane_src<'a>(
    src: u8,
    off: usize,
    regs: &'a [Lane16],
    mask: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> LaneSrc<'a> {
    if src < 64 {
        return LaneSrc::Lane(&regs[((src as usize) + off) & mask]);
    }
    match src >> 6 {
        SRC_INPUT => inputs.get((src as usize & 63) + off).map_or_else(
            || {
                LaneSrc::Splat(Lane4::splat_f32(f32::from_bits(
                    u32::from(src) ^ (off as u32),
                )))
            },
            LaneSrc::Lane,
        ),
        SRC_UNIFORM => LaneSrc::Splat(Lane4::splat_f32(
            uniforms
                .get((src as usize & 63) + off)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src) ^ (off as u32))),
        )),
        _ => LaneSrc::Splat(Lane4::splat_f32(
            consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)],
        )),
    }
}

/// Materializes the four quads of a resolved lane source so a quad loop branches once.
#[inline(always)]
fn quads_of(src: LaneSrc) -> [Lane4; 4] {
    match src {
        LaneSrc::Lane(v) => v.0,
        LaneSrc::Splat(s) => [s, s, s, s],
    }
}

/// Resolves one contiguous source run into a lane slice or a scalar slice.
enum Run<'a> {
    Lanes(&'a [Lane16]),
    Scalars(&'a [f32]),
}

/// Resolves a contiguous `width`-lane source run, borrowing temporary lanes from `head`/`tail`
/// around the destination run so the output can be written in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run<'a>(
    src: u8,
    width: usize,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> Option<Run<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            let end = base + width;
            if end <= dst {
                head.get(base..end).map(Run::Lanes)
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes..end - dst - dst_lanes)
                    .map(Run::Lanes)
            } else {
                None
            }
        }
        SRC_INPUT => inputs.get(base..base + width).map(Run::Lanes),
        SRC_UNIFORM => uniforms.get(base..base + width).map(Run::Scalars),
        _ => consts.get(base..base + width).map(Run::Scalars),
    }
}

/// A resolved one-lane source: a full lane register or a broadcast scalar.
#[derive(Clone, Copy)]
enum Run1<'a> {
    Lane(&'a Lane16),
    Scalar(f32),
}

impl Run1<'_> {
    #[inline(always)]
    fn lane16(self) -> Lane16 {
        match self {
            Self::Lane(v) => *v,
            Self::Scalar(v) => Lane16::splat_f32(v),
        }
    }

    #[inline(always)]
    fn quad(self, q: usize) -> Lane4 {
        match self {
            Self::Lane(v) => v.0[q],
            Self::Scalar(v) => Lane4::splat_f32(v),
        }
    }
}

/// A resolved three-lane source: three full lane registers or three broadcast scalars.
#[derive(Clone, Copy)]
enum Run3<'a> {
    Lanes(&'a [Lane16; 3]),
    Scalars(&'a [f32; 3]),
}

impl Run3<'_> {
    #[inline(always)]
    fn quad(self, q: usize) -> [Lane4; 3] {
        match self {
            Self::Lanes(s) => [s[0].0[q], s[1].0[q], s[2].0[q]],
            Self::Scalars(s) => [
                Lane4::splat_f32(s[0]),
                Lane4::splat_f32(s[1]),
                Lane4::splat_f32(s[2]),
            ],
        }
    }
}

/// Resolves a one-lane source run without bounds checks in its caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run1<'a>(
    src: u8,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Option<Run1<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            if base < dst {
                head.get(base).map(Run1::Lane)
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes).map(Run1::Lane)
            } else {
                None
            }
        }
        SRC_INPUT => inputs.get(base).map(Run1::Lane),
        SRC_UNIFORM => uniforms.get(base).map(|&v| Run1::Scalar(v)),
        _ => Some(Run1::Scalar(consts[base & (MAX_TAPE_CONSTS - 1)])),
    }
}

/// Resolves a three-lane source run without bounds checks in its caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run3<'a>(
    src: u8,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> Option<Run3<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            let end = base + 3;
            let slice = if end <= dst {
                head.get(base..end)?
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes..end - dst - dst_lanes)?
            } else {
                return None;
            };
            <&[Lane16; 3]>::try_from(slice).ok().map(Run3::Lanes)
        }
        SRC_INPUT => {
            let slice = inputs.get(base..base + 3)?;
            <&[Lane16; 3]>::try_from(slice).ok().map(Run3::Lanes)
        }
        SRC_UNIFORM => {
            let slice = uniforms.get(base..base + 3)?;
            <&[f32; 3]>::try_from(slice).ok().map(Run3::Scalars)
        }
        _ => {
            let slice = consts.get(base..base + 3)?;
            <&[f32; 3]>::try_from(slice).ok().map(Run3::Scalars)
        }
    }
}

/// Loads a hoisted contiguous input, uniform or literal run into its temporary slots.
#[inline(never)]
pub(super) fn tape_load(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let Some(out) = regs.get_mut(dst..dst + width) else {
        return false;
    };
    let base = usize::from(op.a() & 63) | (usize::from(op.c()) << 6);
    match op.a() >> 6 {
        SRC_INPUT => {
            let Some(src) = inputs.get(base..base + width) else {
                return false;
            };
            out.copy_from_slice(src);
        }
        SRC_UNIFORM => {
            let Some(src) = uniforms.get(base..base + width) else {
                return false;
            };
            for (slot, &v) in out.iter_mut().zip(src) {
                *slot = Lane16::splat_f32(v);
            }
        }
        _ => {
            for (k, slot) in out.iter_mut().enumerate() {
                *slot = Lane16::splat_f32(consts[(base + k) & (MAX_TAPE_CONSTS - 1)]);
            }
        }
    }
    true
}

/// Resolves one operand lane as a whole 16-lane register; scalar sources splat all four quads.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane16_src(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    if src < 64 {
        return regs[((src as usize) + off) & (MAX_TEMPS - 1)];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src) ^ (off as u32)))),
        SRC_UNIFORM => Lane16::splat_f32(
            uniforms
                .get((src as usize & 63) + off)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src) ^ (off as u32))),
        ),
        _ => Lane16::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Evaluates a scalar or vector lane op across the four quads of every lane in the run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vbin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let head = op.head_key();
    let width = usize::from(((head >> 5) & 3) as u8) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = usize::from((head >> 8) as u8) & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let kind = (head & 0x1f) as u8;
    let a = (head >> 16) as u8;
    let b = (head >> 24) as u8;
    for k in 0..width {
        let av = lane16_src(a, k, regs, inputs, uniforms, consts);
        let bv = lane16_src(b, k, regs, inputs, uniforms, consts);
        let out = &mut regs[(dst + k) & mask];
        *out = match kind {
            K_VADD | K_ADD => av.add(bv),
            K_VSUB | K_SUB => av.sub(bv),
            K_VMUL | K_MUL => av.mul(bv),
            K_DIV => av.div(bv),
            K_MAX => av.max(bv),
            K_MIN => av.min(bv),
            _ => return false,
        };
    }
    true
}

/// Evaluates one scalar binary lane op over all four quads without a width loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_scalar_bin_head(
    regs: &mut TapeRegs,
    head: u32,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    if head & 0x60 != 0 {
        return false;
    }
    let kind = (head & 0x1f) as u8;
    let dst = usize::from((head >> 8) as u8) & (MAX_TEMPS - 1);
    let a = (head >> 16) as u8;
    let b = (head >> 24) as u8;
    let av = lane16_src(a, 0, regs, inputs, uniforms, consts);
    let bv = lane16_src(b, 0, regs, inputs, uniforms, consts);
    regs[dst] = match kind {
        K_ADD => av.add(bv),
        K_SUB => av.sub(bv),
        K_MUL => av.mul(bv),
        K_DIV => av.div(bv),
        K_MAX => av.max(bv),
        K_MIN => av.min(bv),
        _ => return false,
    };
    true
}

/// Evaluates one scalar binary lane op from an op reference.
#[cfg(test)]
#[inline(always)]
pub(super) fn tape_scalar_bin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    tape_scalar_bin_head(regs, op.head_key(), inputs, uniforms, consts)
}

/// Evaluates `smoothstep` over a contiguous lane run, matching the VM's quad order.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_smoothstep(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let full = op.kind();
    let width = usize::from((full >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let precomputed = full & 0x1f == K_DIV;
    let zero = Lane4::splat_f32(0.0);
    let one = Lane4::splat_f32(1.0);
    let two = Lane4::splat_f32(2.0);
    let three = Lane4::splat_f32(3.0);
    for k in 0..width {
        let x = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let e0 = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let e1 = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            let num = x[q].sub(e0[q]);
            let raw = if precomputed {
                num.mul(e1[q])
            } else {
                num.div(e1[q].sub(e0[q]))
            };
            let t = raw.max(zero).min(one);
            out.0[q] = t.mul(t).mul(three.sub(two.mul(t)));
        }
    }
    true
}

/// Evaluates `min(max(src, lo), hi)` over a contiguous lane run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vec_clamp_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let lo = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let hi = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let src = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = src[q].max(lo[q]).min(hi[q]);
        }
    }
    true
}

/// Clamps one scalar lane to `[lo, hi]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_clamp(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    let x = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let lo = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let hi = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    let out = &mut regs[dst];
    for q in 0..4 {
        out.0[q] = x[q].max(lo[q]).min(hi[q]);
    }
    true
}

/// Evaluates a vector-times-scalar multiply (`VMULS`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vmuls(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out, tail) = rest.split_at_mut(width);
    let Some(a) = resolve_run(
        op.a(),
        width,
        head,
        tail,
        dst,
        width,
        inputs,
        uniforms,
        consts,
    ) else {
        return false;
    };
    let Some(s) = resolve_run1(op.b(), head, tail, dst, width, inputs, uniforms, consts) else {
        return false;
    };
    let factor = s.lane16();
    match a {
        Run::Lanes(xs) => {
            for (slot, x) in out.iter_mut().zip(xs) {
                *slot = x.mul(factor);
            }
        }
        Run::Scalars(xs) => {
            for (slot, &x) in out.iter_mut().zip(xs) {
                *slot = Lane16::splat_f32(x).mul(factor);
            }
        }
    }
    true
}

/// Evaluates one quad of a vector fused multiply-add with a scalar factor.
#[inline(always)]
fn fmadds_quad(a: Lane4, s: Lane4, c: Lane4, sub: bool) -> Lane4 {
    if sub {
        a.mul_sub(s, c)
    } else {
        a.mul_add(s, c)
    }
}

/// Evaluates one lane of `VFMADDS` into `regs[(dst + k) & mask]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn vfmadds_lane(
    regs: &mut TapeRegs,
    dst: usize,
    k: usize,
    a_src: u8,
    c_src: u8,
    s: &[Lane4; 4],
    sub: bool,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let a = quads_of(lane_src(a_src, k, regs, mask, inputs, uniforms, consts));
    let c = quads_of(lane_src(c_src, k, regs, mask, inputs, uniforms, consts));
    let out = &mut regs[(dst + k) & mask];
    for q in 0..4 {
        out.0[q] = fmadds_quad(a[q], s[q], c[q], sub);
    }
}

/// Evaluates a vector fused multiply-add with a scalar factor (`VFMADDS`), unrolled over the
/// four lane widths so no loop backedge keeps vectors live across a stack check.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vfmadds(
    regs: &mut TapeRegs,
    head: u32,
    c_byte: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from(((head >> 5) & 3) as u8) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = usize::from((head >> 8) as u8) & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let sub = head & 0x80 != 0;
    let a_src = (head >> 16) as u8;
    let b_src = (head >> 24) as u8;
    let s = quads_of(lane_src(b_src, 0, regs, mask, inputs, uniforms, consts));
    vfmadds_lane(
        regs, dst, 0, a_src, c_byte, &s, sub, inputs, uniforms, consts,
    );
    if width > 1 {
        vfmadds_lane(
            regs, dst, 1, a_src, c_byte, &s, sub, inputs, uniforms, consts,
        );
    }
    if width > 2 {
        vfmadds_lane(
            regs, dst, 2, a_src, c_byte, &s, sub, inputs, uniforms, consts,
        );
    }
    if width > 3 {
        vfmadds_lane(
            regs, dst, 3, a_src, c_byte, &s, sub, inputs, uniforms, consts,
        );
    }
    true
}

/// Evaluates `clamp((a - b) / c, 0, 1)` for one scalar lane.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sub_div_clamp(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let c = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let out = &mut regs[dst];
    for q in 0..4 {
        out.0[q] = a[q].sub(b[q]).div(c[q]).max(zero).min(one);
    }
    true
}

/// Evaluates a fused multiply chain: `(a * s) +/- c`, `c - (a * s)` or `(a * s1) * s2`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vmul_chain(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let kind = op.kind() & 0x1f;
    let s1 = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let s2 = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            let product = a[q].mul(s1[q]);
            out.0[q] = match kind {
                K_VADD => product.add(s2[q]),
                K_VSUB => product.sub(s2[q]),
                K_VMUL => product.mul(s2[q]),
                _ => s2[q].sub(product),
            };
        }
    }
    true
}

/// Borrows `u`/`v` and the four output lanes straight out of `regs` when both inputs are
/// temporary registers outside the output window, so a sample writes in place.
fn sample_window(
    regs: &mut TapeRegs,
    dst: usize,
    u_src: u8,
    v_src: u8,
) -> Option<(&Lane16, &Lane16, &mut [Lane16; 4])> {
    let n = MAX_TEMPS;
    if u_src >> 6 != SRC_TEMP || v_src >> 6 != SRC_TEMP || dst + 4 > n {
        return None;
    }
    let u = u_src as usize & (MAX_TEMPS - 1);
    let v = v_src as usize & (MAX_TEMPS - 1);
    if u >= n || v >= n || (dst..dst + 4).contains(&u) || (dst..dst + 4).contains(&v) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let u_ref = if u < dst {
        head.get(u)?
    } else {
        tail.get(u - dst - 4)?
    };
    let v_ref = if v < dst {
        head.get(v)?
    } else {
        tail.get(v - dst - 4)?
    };
    Some((u_ref, v_ref, out))
}

/// Rare or call-heavy tape ops live in outlined helpers so the dispatch loop keeps few
/// `Lane16` values live across its arms.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d(
    regs: &mut TapeRegs,
    head: u32,
    sampler: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let dst = usize::from((head >> 8) as u8) & (MAX_TEMPS - 1);
    let a_src = (head >> 16) as u8;
    let b_src = (head >> 24) as u8;
    if let Some((u, v, out)) = sample_window(regs, dst, a_src, b_src) {
        sample_2d_16_with(unit, samplers, sampler, u, v, active, out);
        return;
    }
    tape_sample2d_slow(
        regs, dst, a_src, b_src, sampler, inputs, uniforms, consts, samplers, active, unit,
    );
}

/// Evaluates a plain 2D sample at base UVs shifted by scalar or per-lane deltas.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d_shift(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let u = uv_coord(
        op.a(),
        packed & 0x0f,
        regs,
        mask,
        tape,
        inputs,
        uniforms,
        deltas,
    );
    let v = uv_coord(
        op.b(),
        packed >> 4,
        regs,
        mask,
        tape,
        inputs,
        uniforms,
        deltas,
    );
    let sampler = op.c();
    if let Some(out) = regs.get_mut(dst..dst + 4).and_then(|s| s.try_into().ok()) {
        sample_2d_16_with(unit, samplers, sampler, &u, &v, active, out);
        return;
    }
    tape_sample2d_wrapped(regs, dst, sampler, &u, &v, samplers, active, unit);
}

/// Slow sample path for input, uniform, const or overlapping-destination operands.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_slow(
    regs: &mut TapeRegs,
    dst: usize,
    a_src: u8,
    b_src: u8,
    sampler: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let mask = MAX_TEMPS - 1;
    let u = lane_at_slice(a_src, 0, regs, mask, inputs, uniforms, consts);
    let v = lane_at_slice(b_src, 0, regs, mask, inputs, uniforms, consts);
    if let Some(out) = regs.get_mut(dst..dst + 4).and_then(|s| s.try_into().ok()) {
        sample_2d_16_with(unit, samplers, sampler, &u, &v, active, out);
        return;
    }
    tape_sample2d_wrapped(regs, dst, sampler, &u, &v, samplers, active, unit);
}

/// Wraps the four sampled lanes across the end of a small temporary file.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_wrapped(
    regs: &mut TapeRegs,
    dst: usize,
    sampler: u8,
    u: &Lane16,
    v: &Lane16,
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let mask = MAX_TEMPS - 1;
    let mut sampled = [Lane16::zero(); 4];
    sample_2d_16_with(unit, samplers, sampler, u, v, active, &mut sampled);
    for k in 0..4 {
        regs[(dst + k) & mask] = sampled[k];
    }
}

/// Sampler slot packed into a fused sample op's `dst` bits 5-7.
pub(super) fn fused_sampler(op: &MicroOp) -> u8 {
    op.dst() >> 5
}

/// Samples one fused tap on the resolved unit when the run has one, so a multi-tap shader
/// resolves the level, filter and wrap once instead of once per tap.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_with(
    unit: Option<&Fast2DUnit<'_>>,
    samplers: &dyn TextureSampler,
    sampler: u8,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    match unit {
        Some(unit) => unit.sample_into(u, v, active, out),
        None => samplers.sample_2d_16(sampler, u, v, active, out),
    }
}

#[inline(always)]
fn fused_lane<const FMA: bool>(sample: Lane16, w: Lane16, acc: Lane16) -> Lane16 {
    if FMA {
        sample.mul_add(w, acc)
    } else {
        sample.mul(w)
    }
}

#[inline(always)]
fn fused_lane4<const FMA: bool>(sample: Lane4, w: Lane4, acc: Lane4) -> Lane4 {
    if FMA {
        sample.mul_add(w, acc)
    } else {
        sample.mul(w)
    }
}

/// Folds one sampled channel into its accumulator one quad at a time, so the weight and the
/// two channel values stay within eight XMM registers.
#[inline(always)]
fn fused_fold_channel<const FMA: bool>(
    regs: &mut TapeRegs,
    mask: usize,
    dst: usize,
    src: usize,
    w: &Lane16,
) {
    let d = dst & mask;
    let s = src & mask;
    let sample = regs[s];
    let acc = &mut regs[d];
    for q in 0..4 {
        acc.0[q] = fused_lane4::<FMA>(sample.0[q], w.0[q], acc.0[q]);
    }
}

/// Fused sample-plus-mul/madd hot path: samples into the four scratch lanes at the end
/// of `regs`, then folds the sampled channels into `dst` in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_fused<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (op.dst() as usize & 31) & mask;
    if op.a() < 64 && op.b() < 64 {
        let u = op.a() as usize & (MAX_TEMPS - 1);
        let v = op.b() as usize & (MAX_TEMPS - 1);
        let (before, out_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(out_slice).ok() else {
            return;
        };
        let (Some(u_ref), Some(v_ref)) = (before.get(u), before.get(v)) else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), u_ref, v_ref, active, out);
    } else if op.a() >> 6 == SRC_INPUT && op.b() >> 6 == SRC_INPUT {
        let Some(u_ref) = inputs.get((op.a() & 63) as usize) else {
            return;
        };
        let Some(v_ref) = inputs.get((op.b() & 63) as usize) else {
            return;
        };
        let (_, out_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(out_slice).ok() else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), u_ref, v_ref, active, out);
    } else {
        tape_sample2d_fused_slow::<FMA>(regs, op, inputs, uniforms, consts, samplers, active);
        return;
    }
    let w = scalar_lane(op.c(), regs, mask, inputs, uniforms, consts);
    fused_fold_channel::<FMA>(regs, mask, dst, scratch, &w);
    if width > 1 {
        fused_fold_channel::<FMA>(regs, mask, dst + 1, scratch + 1, &w);
    }
    if width > 2 {
        fused_fold_channel::<FMA>(regs, mask, dst + 2, scratch + 2, &w);
    }
    if width > 3 {
        fused_fold_channel::<FMA>(regs, mask, dst + 3, scratch + 3, &w);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d_muls(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_fused::<false>(regs, op, inputs, uniforms, consts, samplers, active, unit);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d_madd(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_fused::<true>(regs, op, inputs, uniforms, consts, samplers, active, unit);
}

/// Resolved scalar UV offsets for one tape evaluation.
pub(super) struct UvDeltas {
    /// Raw scalar values for delta ids 0..MAX_UV_DELTAS-1; the no-delta entry holds -0.0.
    scalar: [f32; MAX_UV_DELTAS],
    /// Bit `i` set when delta slot `i` is a uniform, constant or the no-delta sentinel.
    scalar_mask: u8,
    /// True when every delta slot the tape uses is a uniform, constant or sentinel.
    pub(super) all_scalar: bool,
}

/// Operand context shared by a tape's shifted-sample run.
pub(super) struct RunCtx<'a, 'b> {
    pub(super) deltas: UvDeltas,
    pub(super) inputs: &'a [Lane16],
    pub(super) consts: &'a [f32; MAX_TAPE_CONSTS],
    pub(super) active: &'a Lane16,
    pub(super) fast_unit: Option<(u8, Option<Fast2DUnit<'b>>)>,
}

impl UvDeltas {
    /// The no-delta table: every slot reads its operand instead of a resolved scalar.
    pub(super) fn none() -> Self {
        Self {
            scalar: [0.0; MAX_UV_DELTAS],
            scalar_mask: 0,
            all_scalar: true,
        }
    }

    /// Resolves the tape's scalar UV offsets into `self`; outlined so the hot loop does not
    /// inline the eight-entry table walk.
    #[inline(never)]
    pub(super) fn resolve_into(&mut self, tape: &MicroTape, uniforms: &[f32]) {
        let count = usize::from(tape.uv_delta_count).min(MAX_UV_DELTAS);
        for i in 0..count {
            let src = tape.uv_deltas[i];
            if src == ZERO_DELTA_BYTE {
                // Adding -0.0 is the bit-exact identity for finite, zero and infinite lanes.
                self.scalar[i] = -0.0;
                self.scalar_mask |= 1 << i;
                continue;
            }
            match src >> 6 {
                SRC_UNIFORM => {
                    self.scalar[i] = uniforms
                        .get((src & 63) as usize)
                        .copied()
                        .unwrap_or(f32::from_bits(u32::from(src)));
                    self.scalar_mask |= 1 << i;
                }
                SRC_CONST => {
                    self.scalar[i] = tape.consts[(src as usize) & (MAX_TAPE_CONSTS - 1)];
                    self.scalar_mask |= 1 << i;
                }
                _ => self.all_scalar = false,
            }
        }
    }
}

/// Applies one packed scalar offset nibble to a coordinate without branching on sign:
/// the sign bit flips the scalar sign and the no-delta entry holds -0.0 as the identity.
#[inline(always)]
pub(super) fn apply_scalar_offset(
    base: Lane16,
    packed: u8,
    scalar: &[f32; MAX_UV_DELTAS],
) -> Lane16 {
    let id = packed & 7;
    let sign = u32::from((packed >> 3) & 1) << 31;
    let off = Lane16::splat_f32(f32::from_bits(scalar[id as usize].to_bits() ^ sign));
    base.add(off)
}

/// Resolves one scalar coordinate source to a 16-lane value.
#[inline(always)]
fn uv_base(
    src: u8,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    let tag = src >> 6;
    if tag == SRC_INPUT {
        inputs
            .get((src & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src))))
    } else if tag == SRC_UNIFORM {
        Lane16::splat_f32(
            uniforms
                .get((src & 63) as usize)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        )
    } else if tag == SRC_CONST {
        Lane16::splat_f32(consts[(src as usize) & (MAX_TAPE_CONSTS - 1)])
    } else {
        regs[(src as usize) & mask]
    }
}

/// Resolves one scalar operand, checking constants and uniforms before inputs and temps.
#[inline(always)]
fn scalar_lane(
    src: u8,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    let tag = src >> 6;
    if tag == SRC_CONST {
        Lane16::splat_f32(consts[(src as usize) & (MAX_TAPE_CONSTS - 1)])
    } else if tag == SRC_UNIFORM {
        Lane16::splat_f32(
            uniforms
                .get((src & 63) as usize)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        )
    } else if tag == SRC_INPUT {
        inputs
            .get((src & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src))))
    } else {
        regs[(src as usize) & mask]
    }
}

/// Resolves one shifted UV coordinate: base plus or minus an optional scalar delta.
#[allow(clippy::too_many_arguments)]
fn uv_coord(
    src: u8,
    delta_id: u8,
    regs: &TapeRegs,
    mask: usize,
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    deltas: &UvDeltas,
) -> Lane16 {
    let base = uv_base(src, regs, mask, inputs, uniforms, &tape.consts);
    let id = delta_id & 7;
    if deltas.scalar_mask & (1 << id) != 0 {
        let off = Lane16::splat_f32(deltas.scalar[id as usize]);
        return if delta_id & 8 != 0 {
            base.sub(off)
        } else {
            base.add(off)
        };
    }
    let d = lane_at_slice(
        tape.uv_deltas[id as usize],
        0,
        regs,
        mask,
        inputs,
        uniforms,
        &tape.consts,
    );
    if delta_id & 8 != 0 {
        base.sub(d)
    } else {
        base.add(d)
    }
}

/// Fused shifted-sample hot path: resolves the offset UVs, samples into the scratch lanes,
/// then folds the sampled channels into `dst` in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_uv<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (op.dst() as usize & 31) & mask;
    let u: Lane16;
    let v: Lane16;
    if deltas.all_scalar && op.a() >> 6 == SRC_INPUT && op.b() >> 6 == SRC_INPUT {
        let u_base = inputs
            .get((op.a() & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(op.a()))));
        u = apply_scalar_offset(u_base, packed & 0x0f, &deltas.scalar);
        let v_base = inputs
            .get((op.b() & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(op.b()))));
        v = apply_scalar_offset(v_base, packed >> 4, &deltas.scalar);
    } else {
        u = uv_coord(
            op.a(),
            packed & 0x0f,
            regs,
            mask,
            tape,
            inputs,
            uniforms,
            deltas,
        );
        v = uv_coord(
            op.b(),
            packed >> 4,
            regs,
            mask,
            tape,
            inputs,
            uniforms,
            deltas,
        );
    }
    {
        let (_, scratch_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(scratch_slice).ok() else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), &u, &v, active, out);
    }
    let w = scalar_lane(op.c(), regs, mask, inputs, uniforms, &tape.consts);
    fused_fold_channel::<FMA>(regs, mask, dst, scratch, &w);
    if width > 1 {
        fused_fold_channel::<FMA>(regs, mask, dst + 1, scratch + 1, &w);
    }
    if width > 2 {
        fused_fold_channel::<FMA>(regs, mask, dst + 2, scratch + 2, &w);
    }
    if width > 3 {
        fused_fold_channel::<FMA>(regs, mask, dst + 3, scratch + 3, &w);
    }
}

/// Cold fused-sample path for uniform, constant or mixed UV operands.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_fused_slow<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) {
    let mask = MAX_TEMPS - 1;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let dst = op.dst() as usize & mask;
    let u = lane_at_slice(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let v = lane_at_slice(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let w = lane_at_slice(op.c(), 0, regs, mask, inputs, uniforms, consts);
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_2d_16(fused_sampler(op), &u, &v, active, &mut sampled);
    for (k, s) in sampled.iter().enumerate().take(width) {
        let idx = (dst + k) & mask;
        let acc = regs[idx];
        regs[idx] = fused_lane::<FMA>(*s, w, acc);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d_muls_uv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_uv::<false>(
        regs, op, packed, inputs, uniforms, samplers, active, tape, deltas, unit,
    );
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sample2d_madd_uv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_uv::<true>(
        regs, op, packed, inputs, uniforms, samplers, active, tape, deltas, unit,
    );
}

/// Folds one sampled lane into an accumulator lane with fused multiply-add.
#[inline(always)]
fn fold_channel_lane(acc: &mut Lane16, sample: &Lane16, w: &Lane16) {
    for q in 0..4 {
        acc.0[q] = sample.0[q].mul_add(w.0[q], acc.0[q]);
    }
}

/// Evaluates a run of shifted madd taps sharing one sampler, destination and base UV inputs,
/// hoisting the base coordinates and folding through disjoint accumulator and scratch slices.
#[inline(never)]
pub(super) fn tape_sample2d_madd_uv_run(
    regs: &mut TapeRegs,
    ops: &[MicroOp],
    uv_ops: &[u8],
    run: &RunCtx<'_, '_>,
) -> usize {
    let Some(first) = ops.first() else { return 0 };
    let Some(unit) = run.fast_unit.as_ref().and_then(|(_, unit)| unit.as_ref()) else {
        return 0;
    };
    let inputs = run.inputs;
    let consts = run.consts;
    let active = run.active;
    let scalar = &run.deltas.scalar;
    let kind = first.kind();
    let width = usize::from((kind >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (first.dst() as usize & 31) & mask;
    let (head, tail) = regs.split_at_mut(scratch);
    let Ok(scratch_arr) = <&mut [Lane16; 4]>::try_from(tail) else {
        return 0;
    };
    let Some(acc) = head.get_mut(dst..dst + width) else {
        return 0;
    };
    let u_base = inputs
        .get((first.a() & 63) as usize)
        .copied()
        .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(first.a()))));
    let v_base = inputs
        .get((first.b() & 63) as usize)
        .copied()
        .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(first.b()))));
    let first_key = first.head_key();
    let mut used = 0usize;
    for (op, &packed) in ops.iter().zip(uv_ops) {
        if op.head_key() != first_key || op.c() < (SRC_CONST << 6) {
            break;
        }
        let u = apply_scalar_offset(u_base, packed & 0x0f, scalar);
        let v = apply_scalar_offset(v_base, packed >> 4, scalar);
        unit.sample_into(&u, &v, active, scratch_arr);
        let w = Lane16::splat_f32(consts[(op.c() as usize) & (MAX_TAPE_CONSTS - 1)]);
        fold_channel_lane(&mut acc[0], &scratch_arr[0], &w);
        if width > 1 {
            fold_channel_lane(&mut acc[1], &scratch_arr[1], &w);
        }
        if width > 2 {
            fold_channel_lane(&mut acc[2], &scratch_arr[2], &w);
        }
        if width > 3 {
            fold_channel_lane(&mut acc[3], &scratch_arr[3], &w);
        }
        used += 1;
    }
    used
}

/// Masks one comparison quad by the active lanes and returns its 4-bit lane mask.
#[inline(always)]
fn discard_bits(cond: Lane4, active: Lane4, all: bool) -> u16 {
    let masked = if all { cond } else { cond.and(active) };
    masked.bitmask() as u16
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_discard_if(
    regs: &TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    active: &Lane16,
    discard_mask: &mut u16,
) {
    let mask = MAX_TEMPS - 1;
    let cond = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let all = active.mask_all();
    let mut bits = 0u16;
    for (q, c) in cond.iter().enumerate() {
        bits |= discard_bits(*c, active.0[q], all) << (q * 4);
    }
    *discard_mask |= bits;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_discard_cmp(
    regs: &TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    active: &Lane16,
    discard_mask: &mut u16,
) {
    let mask = MAX_TEMPS - 1;
    let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let cond = match op.c() {
        CMP_LT => [a[0].lt(b[0]), a[1].lt(b[1]), a[2].lt(b[2]), a[3].lt(b[3])],
        CMP_LE => [a[0].le(b[0]), a[1].le(b[1]), a[2].le(b[2]), a[3].le(b[3])],
        CMP_GT => [a[0].gt(b[0]), a[1].gt(b[1]), a[2].gt(b[2]), a[3].gt(b[3])],
        CMP_GE => [a[0].ge(b[0]), a[1].ge(b[1]), a[2].ge(b[2]), a[3].ge(b[3])],
        CMP_EQ => [a[0].eq(b[0]), a[1].eq(b[1]), a[2].eq(b[2]), a[3].eq(b[3])],
        _ => [a[0].ne(b[0]), a[1].ne(b[1]), a[2].ne(b[2]), a[3].ne(b[3])],
    };
    let all = active.mask_all();
    let mut bits = 0u16;
    for (q, c) in cond.iter().enumerate() {
        bits |= discard_bits(*c, active.0[q], all) << (q * 4);
    }
    *discard_mask |= bits;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_select(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let full = op.kind();
    let width = usize::from((full >> 5) & 3) + 1;
    let vector = full & 0x80 != 0;
    let cond = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    if !vector {
        let t = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
        let f = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
        for q in 0..4 {
            regs[dst].0[q] = Lane4::select(cond[q], t[q], f[q]);
        }
        return;
    }
    for k in 0..width {
        let t = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let f = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = Lane4::select(cond[q], t[q], f[q]);
        }
    }
}

/// Computes one quad of `pow`, outlined so only one quad's polynomial is live.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_pow_quad(
    regs: &mut TapeRegs,
    dst: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let a = lane_at_q_slice(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
    let b = lane_at_q_slice(op.b(), 0, q, regs, mask, inputs, uniforms, consts);
    regs[dst].0[q] = a.pow(b);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_pow(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let dst = op.dst() as usize & (MAX_TEMPS - 1);
    for q in 0..4 {
        tape_pow_quad(regs, dst, q, op, inputs, uniforms, consts);
    }
}

/// Evaluates `a + (b - a) * t` over a contiguous lane run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vec_mix_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let t = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let b = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = b[q].sub(a[q]).mul_add(t[q], a[q]);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sqrt(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if op.kind() & 0x80 != 0 {
        let x = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
        let y = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[dst];
        for q in 0..4 {
            out.0[q] = y[q].mul_add(y[q], x[q].mul(x[q])).sqrt();
        }
        return;
    }
    let quads = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let out = &mut regs[dst];
    if op.kind() & 0x1f == K_SQRT {
        for (slot, qv) in out.0.iter_mut().zip(quads) {
            *slot = qv.sqrt();
        }
    } else {
        for (slot, qv) in out.0.iter_mut().zip(quads) {
            *slot = qv.rsqrt();
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_dot3(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 1 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(1);
    let Ok(out) = <&mut [Lane16; 1]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(op.a(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(op.b(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let addend = if op.kind() & 0x80 != 0 {
        let Some(c) = resolve_run1(op.c(), head, tail, dst, 1, inputs, uniforms, consts) else {
            return false;
        };
        Some(c)
    } else {
        None
    };
    let mut quads = [Lane4::zero(); 4];
    for (q, slot) in quads.iter_mut().enumerate() {
        let av = a.quad(q);
        let bv = b.quad(q);
        let mut d = av[0].mul(bv[0]).add(av[1].mul(bv[1])).add(av[2].mul(bv[2]));
        if let Some(c) = addend {
            d = d.add(c.quad(q));
        }
        *slot = d;
    }
    out[0] = Lane16(quads);
    true
}

/// Normalizes one quad, matching the `Lane16` operation order bit for bit.
#[inline(always)]
fn norm3_quad(x: Lane4, y: Lane4, z: Lane4) -> (Lane4, Lane4, Lane4) {
    let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
    let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
    (x.mul(inv), y.mul(inv), z.mul(inv))
}

/// Normalizes two quads together so both square-root and divide chains are in flight.
#[inline(always)]
fn norm3_pair(a: [Lane4; 3], b: [Lane4; 3]) -> ([Lane4; 3], [Lane4; 3]) {
    let d0 = a[0].mul(a[0]).add(a[1].mul(a[1])).add(a[2].mul(a[2]));
    let d1 = b[0].mul(b[0]).add(b[1].mul(b[1])).add(b[2].mul(b[2]));
    let lim = Lane4::splat_f32(1e-8);
    let one = Lane4::splat_f32(1.0);
    let m0 = d0.max(lim);
    let m1 = d1.max(lim);
    let s0 = m0.sqrt();
    let s1 = m1.sqrt();
    let inv0 = one.div(s0);
    let inv1 = one.div(s1);
    (
        [a[0].mul(inv0), a[1].mul(inv0), a[2].mul(inv0)],
        [b[0].mul(inv1), b[1].mul(inv1), b[2].mul(inv1)],
    )
}

/// Writes two normalized quads into consecutive quad slots of `out`.
#[inline(always)]
fn norm3_store_pair(out: &mut [Lane16; 3], q: usize, a: [Lane4; 3], b: [Lane4; 3]) {
    let (lo, hi) = (q & 3, (q + 1) & 3);
    out[0].0[lo] = a[0];
    out[1].0[lo] = a[1];
    out[2].0[lo] = a[2];
    out[0].0[hi] = b[0];
    out[1].0[hi] = b[1];
    out[2].0[hi] = b[2];
}

/// Broadcasts one normalized quad into all four quad slots of `out`.
#[inline(always)]
fn norm3_store_all(out: &mut [Lane16; 3], n: [Lane4; 3]) {
    for q in 0..4 {
        out[0].0[q] = n[0];
        out[1].0[q] = n[1];
        out[2].0[q] = n[2];
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_norm3(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 3 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(3);
    let Ok(out) = <&mut [Lane16; 3]>::try_from(out_slice) else {
        return false;
    };
    let Some(src) = resolve_run3(op.a(), head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    match src {
        Run3::Lanes(s) => {
            let (n0, n1) = norm3_pair(
                [s[0].0[0], s[1].0[0], s[2].0[0]],
                [s[0].0[1], s[1].0[1], s[2].0[1]],
            );
            norm3_store_pair(out, 0, n0, n1);
            let (n2, n3) = norm3_pair(
                [s[0].0[2], s[1].0[2], s[2].0[2]],
                [s[0].0[3], s[1].0[3], s[2].0[3]],
            );
            norm3_store_pair(out, 2, n2, n3);
        }
        Run3::Scalars(s) => {
            let (nx, ny, nz) = norm3_quad(
                Lane4::splat_f32(s[0]),
                Lane4::splat_f32(s[1]),
                Lane4::splat_f32(s[2]),
            );
            norm3_store_all(out, [nx, ny, nz]);
        }
    }
    true
}

/// Splats a resolved scalar three-lane run into three broadcast quads.
#[inline(always)]
fn splat3(s: &[f32; 3]) -> [Lane4; 3] {
    [
        Lane4::splat_f32(s[0]),
        Lane4::splat_f32(s[1]),
        Lane4::splat_f32(s[2]),
    ]
}

/// Normalizes two pairs of summed quads, issuing both square roots and divides together.
#[inline(always)]
fn norm3_norm_pair(m0: [Lane4; 3], m1: [Lane4; 3]) -> ([Lane4; 3], [Lane4; 3]) {
    let lim = Lane4::splat_f32(1e-8);
    let one = Lane4::splat_f32(1.0);
    let d0 = m0[0].mul(m0[0]).add(m0[1].mul(m0[1])).add(m0[2].mul(m0[2]));
    let d1 = m1[0].mul(m1[0]).add(m1[1].mul(m1[1])).add(m1[2].mul(m1[2]));
    let r0 = d0.max(lim).sqrt();
    let r1 = d1.max(lim).sqrt();
    let i0 = one.div(r0);
    let i1 = one.div(r1);
    (
        [m0[0].mul(i0), m0[1].mul(i0), m0[2].mul(i0)],
        [m1[0].mul(i1), m1[1].mul(i1), m1[2].mul(i1)],
    )
}

/// Normalizes one summed quad into its three channels.
#[inline(always)]
fn norm3_norm_quad(m: [Lane4; 3]) -> [Lane4; 3] {
    let d = m[0].mul(m[0]).add(m[1].mul(m[1])).add(m[2].mul(m[2]));
    let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
    [m[0].mul(inv), m[1].mul(inv), m[2].mul(inv)]
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_norm3_bin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let head = op.head_key();
    let mask = MAX_TEMPS - 1;
    let dst = usize::from((head >> 8) as u8) & mask;
    let a_src = (head >> 16) as u8;
    let b_src = (head >> 24) as u8;
    let sign_bits = if head & 0x80 != 0 { 0x8000_0000u32 } else { 0 };
    if dst + 3 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(3);
    let Ok(out) = <&mut [Lane16; 3]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(a_src, head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(b_src, head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    let sign = Lane4::splat_f32(f32::from_bits(sign_bits));
    match (&a, &b) {
        (Run3::Lanes(a), Run3::Lanes(b)) => {
            for q in (0..4).step_by(2) {
                let (lo, hi) = (q & 3, (q + 1) & 3);
                let m0 = [
                    a[0].0[lo].add(b[0].0[lo].xor(sign)),
                    a[1].0[lo].add(b[1].0[lo].xor(sign)),
                    a[2].0[lo].add(b[2].0[lo].xor(sign)),
                ];
                let m1 = [
                    a[0].0[hi].add(b[0].0[hi].xor(sign)),
                    a[1].0[hi].add(b[1].0[hi].xor(sign)),
                    a[2].0[hi].add(b[2].0[hi].xor(sign)),
                ];
                let (n0, n1) = norm3_norm_pair(m0, m1);
                norm3_store_pair(out, q, n0, n1);
            }
        }
        (Run3::Lanes(a), Run3::Scalars(s)) => {
            let b = splat3(s);
            let b = [b[0].xor(sign), b[1].xor(sign), b[2].xor(sign)];
            for q in (0..4).step_by(2) {
                let (lo, hi) = (q & 3, (q + 1) & 3);
                let m0 = [
                    a[0].0[lo].add(b[0]),
                    a[1].0[lo].add(b[1]),
                    a[2].0[lo].add(b[2]),
                ];
                let m1 = [
                    a[0].0[hi].add(b[0]),
                    a[1].0[hi].add(b[1]),
                    a[2].0[hi].add(b[2]),
                ];
                let (n0, n1) = norm3_norm_pair(m0, m1);
                norm3_store_pair(out, q, n0, n1);
            }
        }
        (Run3::Scalars(s), Run3::Lanes(b)) => {
            let a = splat3(s);
            for q in (0..4).step_by(2) {
                let (lo, hi) = (q & 3, (q + 1) & 3);
                let m0 = [
                    a[0].add(b[0].0[lo].xor(sign)),
                    a[1].add(b[1].0[lo].xor(sign)),
                    a[2].add(b[2].0[lo].xor(sign)),
                ];
                let m1 = [
                    a[0].add(b[0].0[hi].xor(sign)),
                    a[1].add(b[1].0[hi].xor(sign)),
                    a[2].add(b[2].0[hi].xor(sign)),
                ];
                let (n0, n1) = norm3_norm_pair(m0, m1);
                norm3_store_pair(out, q, n0, n1);
            }
        }
        (Run3::Scalars(sa), Run3::Scalars(sb)) => {
            let a = splat3(sa);
            let b = splat3(sb);
            let m = [
                a[0].add(b[0].xor(sign)),
                a[1].add(b[1].xor(sign)),
                a[2].add(b[2].xor(sign)),
            ];
            norm3_store_all(out, norm3_norm_quad(m));
        }
    }
    true
}

/// Computes a 3-component dot product then clamps it with the scalar operand.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_dot3_max(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 1 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(1);
    let Ok(out) = <&mut [Lane16; 1]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(op.a(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(op.b(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(cap) = resolve_run1(op.c(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    for q in 0..4 {
        let av = a.quad(q);
        let bv = b.quad(q);
        let dot = av[0].mul(bv[0]).add(av[1].mul(bv[1])).add(av[2].mul(bv[2]));
        out[0].0[q] = dot.max(cap.quad(q));
    }
    true
}

/// Evaluates the cold scalar and vector tape ops from a runtime-length temporary file, so
/// all four `eval_tape_ops` monomorphizations share one copy of these arms.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_cold_op(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let kind = op.kind() & 0x1f;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    match kind {
        K_MOV => {
            let v = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            regs[dst] = Lane16(v);
        }
        K_NEG => {
            let v = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let not = op.kind() & 0x80 != 0;
            let mut out = [Lane4::zero(); 4];
            for q in 0..4 {
                out[q] = if not { v[q].not() } else { v[q].neg() };
            }
            regs[dst] = Lane16(out);
        }
        K_CMP => {
            let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
            let mut out = [Lane4::zero(); 4];
            match op.c() {
                CMP_LT => {
                    for q in 0..4 {
                        out[q] = a[q].lt(b[q]);
                    }
                }
                CMP_LE => {
                    for q in 0..4 {
                        out[q] = a[q].le(b[q]);
                    }
                }
                CMP_GT => {
                    for q in 0..4 {
                        out[q] = a[q].gt(b[q]);
                    }
                }
                CMP_GE => {
                    for q in 0..4 {
                        out[q] = a[q].ge(b[q]);
                    }
                }
                CMP_EQ => {
                    for q in 0..4 {
                        out[q] = a[q].eq(b[q]);
                    }
                }
                _ => {
                    for q in 0..4 {
                        out[q] = a[q].ne(b[q]);
                    }
                }
            }
            regs[dst] = Lane16(out);
        }
        K_AND => {
            let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
            let mut out = [Lane4::zero(); 4];
            if op.kind() & 0x80 != 0 {
                let acc = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
                let one = Lane4::splat_f32(1.0);
                for q in 0..4 {
                    out[q] = acc[q].add(b[q].ge(a[q]).and(one));
                }
                regs[dst] = Lane16(out);
            } else {
                for q in 0..4 {
                    out[q] = a[q].and(b[q]);
                }
                regs[dst] = Lane16(out);
            }
        }
        K_VFMADD => {
            for k in 0..width {
                let x = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
                let y = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
                let z = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
                let mut out = [Lane4::zero(); 4];
                for q in 0..4 {
                    out[q] = x[q].mul_add(y[q], z[q]);
                }
                regs[(dst + k) & mask] = Lane16(out);
            }
        }
        _ => {
            let Some(Some(run)) = COLD_OPS.get(usize::from(kind & 0x1f)) else {
                return false;
            };
            return run(regs, op, inputs, uniforms, consts);
        }
    }
    true
}

type ColdFn = fn(&mut TapeRegs, &MicroOp, &[Lane16], &[f32], &[f32; MAX_TAPE_CONSTS]) -> bool;

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_load_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    tape_load(regs, op, inputs, uniforms, consts)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_clamp_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    if op.kind() & 0x80 != 0 {
        tape_sub_div_clamp(regs, op, inputs, uniforms, consts)
    } else {
        tape_clamp(regs, op, inputs, uniforms, consts)
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_select_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    tape_select(regs, op, inputs, uniforms, consts);
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_pow_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    if op.kind() & 0x80 != 0 {
        tape_vec_mix_s(regs, op, inputs, uniforms, consts);
    } else {
        tape_pow(regs, op, inputs, uniforms, consts);
    }
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sqrt_entry(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    tape_sqrt(regs, op, inputs, uniforms, consts);
    true
}

/// Runtime-indexed dispatch so `wasm-opt` cannot single-caller inline these cold helpers.
static COLD_OPS: [Option<ColdFn>; 32] = {
    let mut table: [Option<ColdFn>; 32] = [None; 32];
    table[K_SELECT as usize] = Some(tape_select_entry);
    table[K_CLAMP as usize] = Some(tape_clamp_entry);
    table[K_POW as usize] = Some(tape_pow_entry);
    table[K_SQRT as usize] = Some(tape_sqrt_entry);
    table[K_RSQRT as usize] = Some(tape_sqrt_entry);
    table[K_LOAD as usize] = Some(tape_load_entry);
    table
};

/// Applies one fast-range `sin` pair with shared constants, matching `sin_fast_v128` exactly.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_fast_pair(
    x0: Lane4,
    x1: Lane4,
    inv_pi: Lane4,
    zero: Lane4,
    pi1: Lane4,
    pi2: Lane4,
    pi3: Lane4,
    c1: Lane4,
    c3: Lane4,
    c5: Lane4,
    c7: Lane4,
) -> (Lane4, Lane4) {
    let k0 = x0.mul(inv_pi).round().add(zero);
    let k1 = x1.mul(inv_pi).round().add(zero);
    let r0 = x0.sub(k0.mul(pi1)).sub(k0.mul(pi2)).sub(k0.mul(pi3));
    let r1 = x1.sub(k1.mul(pi1)).sub(k1.mul(pi2)).sub(k1.mul(pi3));
    let s0 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k0.0), 31);
    let s1 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k1.0), 31);
    let r20 = r0.mul(r0);
    let r21 = r1.mul(r1);
    let r40 = r20.mul(r20);
    let r41 = r21.mul(r21);
    let p0 = r40.mul_add(c7.mul_add(r20, c5), c3.mul_add(r20, c1));
    let p1 = r41.mul_add(c7.mul_add(r21, c5), c3.mul_add(r21, c1));
    let y0 = r0.mul(p0);
    let y1 = r1.mul(p1);
    (
        Lane4(core::arch::wasm32::v128_xor(y0.0, s0)),
        Lane4(core::arch::wasm32::v128_xor(y1.0, s1)),
    )
}

/// Writes `sin` for all 16 lanes; on wasm SIMD the in-range case shares one constant setup
/// across two-quad pairs, and the exact per-lane fallback stays outlined.
#[inline(always)]
fn sin_quads_into(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let lim = Lane4::splat_f32(65_536.0);
        let fast = x0
            .abs()
            .le(lim)
            .and(x1.abs().le(lim))
            .and(x2.abs().le(lim))
            .and(x3.abs().le(lim));
        if fast.mask_all() {
            let inv_pi = Lane4::splat_f32(core::f32::consts::FRAC_1_PI);
            let zero = Lane4::splat_f32(0.0);
            let pi1 = Lane4::splat_f32(3.140_625);
            let pi2 = Lane4::splat_f32(0.000_961_303_7);
            let pi3 = Lane4::splat_f32(6.349_878_8e-6);
            let c1 = Lane4::splat_f32(0.999_999_2);
            let c3 = Lane4::splat_f32(-0.166_656_76);
            let c5 = Lane4::splat_f32(0.008_313_191);
            let c7 = Lane4::splat_f32(-0.000_185_225_39);
            let (y0, y1) = sin_fast_pair(x0, x1, inv_pi, zero, pi1, pi2, pi3, c1, c3, c5, c7);
            out.0[0] = y0;
            out.0[1] = y1;
            let (y2, y3) = sin_fast_pair(x2, x3, inv_pi, zero, pi1, pi2, pi3, c1, c3, c5, c7);
            out.0[2] = y2;
            out.0[3] = y3;
            return;
        }
        sin_lane16_slow(x0, x1, x2, x3, out);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out.0[0] = x0.sin();
        out.0[1] = x1.sin();
        out.0[2] = x2.sin();
        out.0[3] = x3.sin();
    }
}

#[cfg(test)]
#[inline(always)]
pub(super) fn sin_lane16(v: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    sin_quads_into(v.0[0], v.0[1], v.0[2], v.0[3], &mut out);
    out
}

/// Exact per-lane sine for angles outside the polynomial range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
fn sin_lane16_slow(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    out.0[0] = x0.sin();
    out.0[1] = x1.sin();
    out.0[2] = x2.sin();
    out.0[3] = x3.sin();
}

/// Applies one fast-range `cos` pair with shared constants, matching `cos_fast_v128` exactly.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cos_fast_pair(
    x0: Lane4,
    x1: Lane4,
    inv_pi: Lane4,
    pi1: Lane4,
    pi2: Lane4,
    pi3: Lane4,
    c2: Lane4,
    c4: Lane4,
    c6: Lane4,
    c8: Lane4,
    one: Lane4,
) -> (Lane4, Lane4) {
    let k0 = x0.mul(inv_pi).round();
    let k1 = x1.mul(inv_pi).round();
    let r0 = x0.sub(k0.mul(pi1)).sub(k0.mul(pi2)).sub(k0.mul(pi3));
    let r1 = x1.sub(k1.mul(pi1)).sub(k1.mul(pi2)).sub(k1.mul(pi3));
    let s0 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k0.0), 31);
    let s1 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k1.0), 31);
    let r20 = r0.mul(r0);
    let r21 = r1.mul(r1);
    let r40 = r20.mul(r20);
    let r41 = r21.mul(r21);
    let p010 = c2.mul_add(r20, one);
    let p011 = c2.mul_add(r21, one);
    let p230 = c6.mul_add(r20, c4);
    let p231 = c6.mul_add(r21, c4);
    let p0 = r40.mul_add(c8.mul_add(r40, p230), p010);
    let p1 = r41.mul_add(c8.mul_add(r41, p231), p011);
    (
        Lane4(core::arch::wasm32::v128_xor(p0.0, s0)),
        Lane4(core::arch::wasm32::v128_xor(p1.0, s1)),
    )
}

/// Writes `cos` for all 16 lanes; on wasm SIMD the in-range case shares one constant setup
/// across two-quad pairs, and the exact per-lane fallback stays outlined.
#[inline(always)]
fn cos_quads_into(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let lim = Lane4::splat_f32(65_536.0);
        let fast = x0
            .abs()
            .le(lim)
            .and(x1.abs().le(lim))
            .and(x2.abs().le(lim))
            .and(x3.abs().le(lim));
        if fast.mask_all() {
            let inv_pi = Lane4::splat_f32(core::f32::consts::FRAC_1_PI);
            let pi1 = Lane4::splat_f32(3.140_625);
            let pi2 = Lane4::splat_f32(0.000_961_303_7);
            let pi3 = Lane4::splat_f32(6.349_878_8e-6);
            let c2 = Lane4::splat_f32(-0.499_999_9);
            let c4 = Lane4::splat_f32(0.041_665_67);
            let c6 = Lane4::splat_f32(-0.001_386_861_1);
            let c8 = Lane4::splat_f32(0.000_023_476_086);
            let one = Lane4::splat_f32(1.0);
            let (y0, y1) = cos_fast_pair(x0, x1, inv_pi, pi1, pi2, pi3, c2, c4, c6, c8, one);
            out.0[0] = y0;
            out.0[1] = y1;
            let (y2, y3) = cos_fast_pair(x2, x3, inv_pi, pi1, pi2, pi3, c2, c4, c6, c8, one);
            out.0[2] = y2;
            out.0[3] = y3;
            return;
        }
        cos_lane16_slow(x0, x1, x2, x3, out);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out.0[0] = x0.cos();
        out.0[1] = x1.cos();
        out.0[2] = x2.cos();
        out.0[3] = x3.cos();
    }
}

#[cfg(test)]
#[inline(always)]
pub(super) fn cos_lane16(v: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    cos_quads_into(v.0[0], v.0[1], v.0[2], v.0[3], &mut out);
    out
}

/// Exact per-lane cosine for angles outside the polynomial range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
fn cos_lane16_slow(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    out.0[0] = x0.cos();
    out.0[1] = x1.cos();
    out.0[2] = x2.cos();
    out.0[3] = x3.cos();
}

/// Resolves one quad source into four quads without a by-value `Lane16` return.
#[inline(always)]
fn lane_quads(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> (Lane4, Lane4, Lane4, Lane4) {
    match lane_src(src, off, regs, mask, inputs, uniforms, consts) {
        LaneSrc::Lane(v) => (v.0[0], v.0[1], v.0[2], v.0[3]),
        LaneSrc::Splat(s) => (s, s, s, s),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (x0, x1, x2, x3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `sin(a * b)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sin_mul(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul(b0);
    let x1 = a1.mul(b1);
    let x2 = a2.mul(b2);
    let x3 = a3.mul(b3);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `sin(a * b + c)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_sin_madd(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let (c0, c1, c2, c3) = lane_quads(op.c(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul_add(b0, c0);
    let x1 = a1.mul_add(b1, c1);
    let x2 = a2.mul_add(b2, c2);
    let x3 = a3.mul_add(b3, c3);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `cos(a * b)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_cos_mul(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul(b0);
    let x1 = a1.mul(b1);
    let x2 = a2.mul(b2);
    let x3 = a3.mul(b3);
    cos_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_cos_abs(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if op.c() == EXT_COS {
        let (x0, x1, x2, x3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
        cos_quads_into(x0, x1, x2, x3, &mut regs[dst]);
    } else {
        let v = scalar_lane(op.a(), regs, mask, inputs, uniforms, consts);
        regs[dst] = v.abs();
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_deriv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let Some(aux) = aux else { return false };
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let v = scalar_lane(op.a(), regs, mask, inputs, uniforms, consts);
    let d = match op.c() {
        EXT_DFDX => v.dfdx(),
        EXT_DFDY => v.dfdy(),
        _ => v.fwidth(),
    };
    regs[dst] = if aux.deriv_scale == 1.0 {
        d
    } else {
        d.mul(Lane16::splat_f32(aux.deriv_scale))
    };
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vbin_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let s = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let code = op.c();
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = match code {
                EXT_VADDS => a[q].add(s[q]),
                EXT_VSUBS => a[q].sub(s[q]),
                _ => s[q].sub(a[q]),
            };
        }
    }
    true
}

/// One quad of a scalar unary extension op.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_scalar_unary_quad(
    regs: &mut TapeRegs,
    dst: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let v = lane_at_q_slice(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
    regs[dst].0[q] = match op.c() {
        EXT_FLOOR => v.floor(),
        EXT_FRACT => v.fract(),
        EXT_EXP => v.exp(),
        EXT_EXP2 => v.exp2(),
        EXT_LOG => v.log(),
        EXT_LOG2 => v.log2(),
        _ => return false,
    };
    true
}

/// Evaluates the scalar unary extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_scalar_unary(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    let code = op.c();
    if matches!(code, EXT_FLOOR | EXT_FRACT) {
        let v = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
        let mut out = [Lane4::zero(); 4];
        if code == EXT_FLOOR {
            for q in 0..4 {
                out[q] = v[q].floor();
            }
        } else {
            for q in 0..4 {
                out[q] = v[q].fract();
            }
        }
        regs[dst] = Lane16(out);
        return true;
    }
    for q in 0..4 {
        if !tape_scalar_unary_quad(regs, dst, q, op, inputs, uniforms, consts) {
            return false;
        }
    }
    true
}

#[inline(always)]
fn vec_un_extra_lane(code: u8, v: Lane4) -> Option<Lane4> {
    Some(match code {
        EXT_VNEG => v.neg(),
        EXT_VABS => v.abs(),
        EXT_VSQRT => v.sqrt(),
        EXT_VFLOOR => v.floor(),
        EXT_VFRACT => v.fract(),
        EXT_VEXP => v.exp(),
        EXT_VEXP2 => v.exp2(),
        EXT_VSIN => v.sin(),
        EXT_VCOS => v.cos(),
        _ => return None,
    })
}

/// One quad of a vector unary extension op.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_unary_quad(
    regs: &mut TapeRegs,
    dst: usize,
    off: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let v = lane_at_q_slice(op.a(), off, q, regs, mask, inputs, uniforms, consts);
    let Some(out) = vec_un_extra_lane(op.c(), v) else {
        return false;
    };
    regs[dst].0[q] = out;
    true
}

/// Evaluates the vector unary extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vec_unary(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    for k in 0..width {
        let d = (dst + k) & mask;
        for q in 0..4 {
            if !tape_vec_unary_quad(regs, d, k, q, op, inputs, uniforms, consts) {
                return false;
            }
        }
    }
    true
}

/// Evaluates the scalar-broadcast extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tape_vec_bin_s_extra(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let code = op.c();
    let s = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let one = Lane4::splat_f32(1.0);
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = match code {
                EXT_VMAXS => a[q].max(s[q]),
                EXT_VMINS => a[q].min(s[q]),
                EXT_VDIVS => a[q].div(s[q]),
                EXT_VSTEPS => s[q].ge(a[q]).and(one),
                EXT_VSTEPR => a[q].ge(s[q]).and(one),
                EXT_VDIVR => s[q].div(a[q]),
                _ => return false,
            };
        }
    }
    true
}
